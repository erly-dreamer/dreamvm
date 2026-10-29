#![cfg(feature = "beam")]

//! Real-BEAM oracle for the complete selected send destination boundary.
//!
//! The committed fixture exercises the `send` opcode and external
//! `erlang:send/2,3` calls. Ordinary runtime results match the pinned OTP
//! surface. Distribution and trace rows inspect the typed terminals used by
//! the sole runtime authority.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;

use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::Class as ExceptionClass;

use dreamvm_bif_traits::{BifCostMetadata, BifVisibility};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::{DistSendTarget, ExitReason, ProcessStatus, SpawnOpts};

use dreamvm_resources::{
    DistEvent, OwnedMessageEnvelope, OwnedSeqTraceToken as TransportSeqTraceToken,
    SelectedMessageFrom, StagedToken,
};

use dreamvm_sched::SchedulerExitReason;
use dreamvm_sched::{RunResult, Scheduler};

use dreamvm_term::{BifResolver, OwnedTerm, Pid as DreamPid};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "selected_send_destinations";
const DRIVE_BUDGET: usize = 200_000;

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

fn improper_list(elements: impl IntoIterator<Item = EtfTerm>, tail: EtfTerm) -> EtfTerm {
    EtfTerm::List {
        elements: elements.into_iter().collect(),
        tail: Box::new(tail),
    }
}

fn unexpected_fixture_bif<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("fixture-only selected terminal installs")
}

fn fixture_bif_table() -> BifTable {
    // Force-link both the process and counters inventories. The MagicRef row
    // must execute counters:new/2; every unrelated missing canonical BIF is a
    // fail-closed lowering stub only.
    let _process_anchor = dreamvm_bif_erlang::process::ProcessBifTable::new();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();

    {
        assert!(
            table
                .resolve_bif(&Atom::known("counters"), &Atom::known("new"), 2)
                .is_some(),
            "selected send fixture links the production counters:new/2 row",
        );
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
        .expect("parse selected send destination fixture");
    lower(&repr, bifs).expect("lower selected send destination fixture")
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

#[derive(Debug)]
enum Completion {
    Returned(EtfTerm),
    Raised {
        class: ExceptionClass,
        reason: EtfTerm,
    },
}

struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
    completions: HashMap<dreamvm_term::Pid, Completion>,
}

impl Scenario {
    fn new() -> Self {
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate selected send destination fixture");
        Self {
            scheduler,
            module,
            completions: HashMap::new(),
        }
    }

    fn spawn(&mut self, function: &str, args: &[EtfTerm]) -> DreamPid {
        let function = self.scheduler.atom_table().intern(function).unwrap();
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare selected send fixture arguments");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.module), entry, SpawnOpts::default())
    }

    fn resident(&mut self) -> dreamvm_term::Pid {
        self.scheduler.test_admit_resident(SpawnOpts::default())
    }

    fn terminate_and_retire(&mut self, pid: &dreamvm_term::Pid, reason: ExitReason) {
        self.scheduler.terminate_process(pid, reason);
        self.drive_until_retired(pid);
    }

    fn drive_until_retired(&mut self, pid: &dreamvm_term::Pid) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        for _ in 0..DRIVE_BUDGET {
            if !self.scheduler.test_contains_resident(pid) {
                assert!(!self.scheduler.is_alive(pid));
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "terminated resident {pid:?} did not retire within the bounded drive"
            );
            match self.scheduler.run_one() {
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while retiring send-fixture resident {pid:?}")
                }
                RunResult::Drained => {
                    if let Some(until_timer) = self.scheduler.time_until_next_timer() {
                        let wait = until_timer
                            .min(std::time::Duration::from_millis(10))
                            .min(deadline.saturating_duration_since(std::time::Instant::now()));
                        if !wait.is_zero() {
                            let wait_ms =
                                u64::try_from(wait.as_millis()).unwrap_or(u64::MAX).max(1);
                            self.scheduler.park_for_io_public(wait_ms);
                        }
                    } else {
                        std::thread::yield_now();
                    }
                }
                _ => {}
            }
        }
        panic!("send-fixture resident {pid:?} exceeded the bounded drive budget");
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
                    panic!("send fixture exited before {wanted:?}: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("send fixture raised before {wanted:?}: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving send fixture")
                }
                RunResult::Drained => std::thread::yield_now(),
                _ => {}
            }
        }
        panic!("send fixture did not reach {wanted:?}")
    }

    fn drive_until_completion(&mut self, target: &dreamvm_term::Pid) -> Completion {
        if let Some(completion) = self.completions.remove(target) {
            return completion;
        }
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) => {
                    let completion = Completion::Returned(
                        dreamvm_etf::owned_to_etf(value)
                            .expect("selected send result projects to ETF"),
                    );
                    if &pid == target {
                        return completion;
                    }
                    self.completions.insert(pid, completion);
                }

                RunResult::Exception(
                    pid,
                    dreamvm_sched::SchedulerRunError::OwnedUncaughtException(error),
                ) => {
                    let (class, _, reason, _) = error.into_parts();
                    let completion = Completion::Raised {
                        class,
                        reason: dreamvm_etf::owned_to_etf(reason)
                            .expect("selected send exception projects to ETF"),
                    };
                    if &pid == target {
                        return completion;
                    }
                    self.completions.insert(pid, completion);
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("send fixture raised framework error: {error:?}")
                }
                RunResult::Exited(pid, reason, _) if &pid == target => {
                    panic!("send fixture exited abnormally: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving send fixture")
                }
                RunResult::Drained => std::thread::yield_now(),
                _ => {}
            }
        }
        let state = self.scheduler.test_with_resident(target, |process| {
            (process.status.clone(), process.inbox.message_len())
        });
        panic!("send fixture exceeded its scheduler budget: {state:?}")
    }

    fn waiting_receiver(&mut self) -> dreamvm_term::Pid {
        let receiver = self.spawn("receive_one", &[]);
        self.drive_until_status(&receiver, ProcessStatus::Waiting);
        receiver
    }

    fn register_process(&mut self, name: &str, pid: &dreamvm_term::Pid) -> Atom {
        let name = Atom::from_utf8(name.as_bytes()).expect("registered-name atom");
        let index = self
            .scheduler
            .atom_table()
            .intern(name.as_str())
            .expect("intern registered name");
        self.scheduler
            .test_with_resident_ops(|residents| residents.register_name(index, pid.clone()))
            .expect("register live process");
        name
    }

    fn local_node(&mut self) -> Atom {
        self.scheduler
            .test_with_resident_ops(|residents| residents.local_node())
    }

    fn install_send_trace(&mut self, tracee: &dreamvm_term::Pid, tracer: &dreamvm_term::Pid) {
        let flags = dreamvm_trace::flags::TRACE_SEND;
        self.scheduler
            .test_with_resident_mut_preserving_membership(tracee, |process| {
                process.flags.trace_flags |= flags;
                process.flags.tracer = Some(tracer.clone());
            })
            .expect("send tracee is resident");
        let vm = self.scheduler.vm_registries();
        let mut trace = vm.trace.write().expect("trace registry");
        let reservation = trace
            .reserve_selected_tracee(0, 1)
            .expect("reserve selected tracee");
        drop(
            trace
                .publish_selected_tracee(
                    &reservation,
                    tracee.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags,
                        association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                            dreamvm_trace::registry::SelectedTraceDestination::Process(
                                tracer.clone(),
                            ),
                        ),
                    },
                )
                .expect("publish exact selected tracee"),
        );
    }

    fn deliver_tokenized_go(&mut self, target: &dreamvm_term::Pid) {
        let token = TransportSeqTraceToken::from_scalars(
            OwnedTerm::portable_atom(Atom::known("send_destination")),
            0,
            0,
            true,
            false,
            false,
            false,
            false,
            false,
            None,
        );
        self.scheduler.dist_inbox_sender().push(DistEvent::Send {
            to: target.clone(),
            message: OwnedMessageEnvelope::new(
                OwnedTerm::portable_atom(Atom::known("selected_send_go")),
                StagedToken::Install(token),
                false,
                SelectedMessageFrom::Atom(Atom::known("peer@host")),
            ),
        });
    }
}

fn returned(completion: Completion) -> EtfTerm {
    match completion {
        Completion::Returned(value) => value,
        Completion::Raised { class, reason } => {
            panic!("expected normal return, got {class:?}:{reason:?}")
        }
    }
}

fn assert_badarg(completion: Completion) {
    let Completion::Raised { class, reason } = completion else {
        panic!("send target must raise badarg")
    };
    assert_eq!(class, ExceptionClass::Error);
    assert_eq!(reason, atom("badarg"));
}

fn seq_send_event(
    sender: &dreamvm_term::Pid,
    receiver: EtfTerm,
    message: EtfTerm,
    serial_prev: u8,
    serial_curr: u8,
) -> EtfTerm {
    tuple([
        atom("seq_trace"),
        atom("send_destination"),
        tuple([
            atom("send"),
            tuple([
                EtfTerm::SmallInteger(serial_prev),
                EtfTerm::SmallInteger(serial_curr),
            ]),
            EtfTerm::Pid(sender.to_erly()),
            receiver,
            message,
        ]),
    ])
}

#[test]
fn real_beam_covers_send_opcode_and_external_call_shapes() {
    let module = lower_fixture(&fixture_bif_table());
    for (function, arity) in [("bang", 2), ("bang_wait", 2), ("seq_serial", 2)] {
        assert!(
            function_instructions(&module, function, arity)
                .iter()
                .any(|instruction| matches!(instruction, Instruction::Send)),
            "{function}/{arity} contains the real send opcode",
        );
    }
    assert!(
        function_instructions(&module, "call_send", 2)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::CallExtOnly { .. })),
        "tail erlang:send/2 remains a CallExtOnly",
    );
    assert!(
        function_instructions(&module, "call_send_nontail", 2)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::CallExt { .. })),
        "non-tail erlang:send/2 remains a CallExt",
    );
    assert!(
        function_instructions(&module, "call_send3", 3)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::CallExtOnly { .. })),
        "tail erlang:send/3 remains a CallExtOnly",
    );
    assert!(
        function_instructions(&module, "call_send3_nontail", 3)
            .iter()
            .any(|instruction| matches!(instruction, Instruction::CallExt { .. })),
        "non-tail erlang:send/3 remains a CallExt",
    );
    let magic_ref = function_instructions(&module, "magic_ref_bang", 1);
    assert!(
        magic_ref.iter().any(|instruction| matches!(
            instruction,
            Instruction::GetTupleElement { index: 1, .. }
        )),
        "the counters MagicRef is projected by a real get_tuple_element",
    );
    assert!(
        magic_ref
            .iter()
            .any(|instruction| matches!(instruction, Instruction::Send)),
        "the projected counters MagicRef reaches the real send opcode",
    );
}

#[test]
fn pinned_otp_destination_result_matrix_is_exact() {
    let beam = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let stem = beam.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), io:format(\"~0p\", [{FIXTURE}:otp_matrix()]), halt().",
        stem.display(),
    );
    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .expect("run mise-pinned OTP send fixture");
    assert!(
        output.status.success(),
        "pinned OTP send fixture failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "{live_message,live_message,dead_message,active_alias_message,active_alias_message,expired_alias_message,empty,magic_message,bare_message,bare_message,badarg,tuple_message,tuple_message,tuple_missing,remote_message,badarg,badarg}",
    );
}

#[test]
fn pinned_otp_send3_option_matrix_is_exact() {
    let beam = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let stem = beam.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), io:format(\"~0p\", [{FIXTURE}:send3_matrix()]), halt().",
        stem.display(),
    );
    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .expect("run mise-pinned OTP send/3 fixture");
    assert!(
        output.status.success(),
        "pinned OTP send/3 fixture failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "{ok,empty_options,ok,duplicate_options,badarg,badarg,noconnect,ok,[priority_message,ordinary_before,ordinary_after]}",
        "send/3 accepts duplicate valid options, validates before sending, and honours priority aliases",
    );
}

#[cfg(unix)]
#[test]
fn pinned_otp_connected_remote_noconnect_returns_ok() {
    let suffix = std::process::id();
    let controller = format!("send3_controller_{suffix}");
    let peer = format!("send3_peer_{suffix}");
    let eval = format!(
        "{{ok,Peer,Node}}=peer:start_link(#{{name=>{peer}}}), pong=net_adm:ping(Node), Result=erlang:send({{missing_send3,Node}},connected_message,[noconnect]), io:format(\"~0p\",[{{Result,lists:member(Node,nodes())}}]), peer:stop(Peer), halt()."
    );
    let output = Command::new("mise")
        .args([
            "exec",
            "--",
            "erl",
            "-sname",
            &controller,
            "-noshell",
            "-eval",
            &eval,
        ])
        .output()
        .expect("run connected pinned OTP send/3 fixture");
    assert!(
        output.status.success(),
        "connected pinned OTP send/3 fixture failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "{ok,true}",
        "noconnect suppresses auto-connect, not sends on an established connection",
    );
}

#[cfg(unix)]
#[test]
fn pinned_otp_busy_local_port_nosuspend_is_exact() {
    let beam = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let stem = beam.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Port=open_port({{spawn_executable,\"/bin/sleep\"}},[binary,{{args,[\"1\"]}}]), Name=selected_send3_busy_port, true=register(Name,Port), Bin=binary:copy(<<0>>,1048576), First={FIXTURE}:port_tuple_send3(Name,node(),Bin,[]), Second={FIXTURE}:port_tuple_send3(Name,node(),Bin,[nosuspend]), io:format(\"~0p\",[{{First,Second}}]), unregister(Name), port_close(Port), halt().",
        stem.display(),
    );
    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .expect("run busy-port pinned OTP send/3 fixture");
    assert!(
        output.status.success(),
        "busy-port pinned OTP send/3 fixture failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "{ok,nosuspend}",
        "the first command crosses the busy watermark and nosuspend rejects the next command",
    );
}

#[test]
fn pinned_otp_dead_alias_and_missing_tuple_seq_rules_are_exact() {
    let beam = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let stem = beam.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), io:format(\"~0p\", [{FIXTURE}:otp_seq_matrix()]), halt().",
        stem.display(),
    );
    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .expect("run mise-pinned OTP seq send fixture");
    assert!(
        output.status.success(),
        "pinned OTP seq fixture failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "{{{0,0},{0,0},dead_seq},{{0,0},{0,1},alias_seq},{{0,0},{0,0},tuple_seq}}",
        "dead pids and missing local tuples suppress seq advance, while an expired alias still advances",
    );
}

#[test]
fn pinned_otp_alias_and_live_seq_events_are_exact() {
    let beam = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let stem = beam.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), io:format(\"~0p\", [{FIXTURE}:otp_seq_event_matrix()]), halt().",
        stem.display(),
    );
    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .expect("run mise-pinned OTP seq event fixture");
    assert!(
        output.status.success(),
        "pinned OTP seq event fixture failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "{{serial,{0,0}},{serial,{0,3}},[{active_alias,{0,1}},{expired_alias,{0,2}},{live_pid,{0,3}}]}",
        "active and expired aliases retain their authored refs while each send advances only the clock",
    );
}

#[test]
fn pinned_otp_invalid_target_trace_order_is_exact() {
    let beam = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let stem = beam.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), io:format(\"~0p\", [{FIXTURE}:otp_invalid_trace_matrix()]), halt().",
        stem.display(),
    );
    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .expect("run mise-pinned OTP invalid send trace fixture");
    assert!(
        output.status.success(),
        "pinned OTP invalid send trace fixture failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("OTP output is UTF-8"),
        "{badarg,badarg,badarg,[{send,missing_atom,selected_send_trace_missing_atom},{send,unsupported_integer,17}]}",
        "missing atoms and arbitrary non-tuples trace before badarg; malformed registered tuples reject before tracing",
    );
}

#[test]
fn terminate_process_uses_its_vm_clock_under_another_vm_context() {
    let mut target = Scenario::new();
    let target_clock = target.scheduler.enable_virtual_clock();
    target_clock.freeze();
    let dead = target.resident();

    let mut foreign = Scenario::new();
    let foreign_clock = foreign.scheduler.enable_virtual_clock();
    foreign_clock.freeze();
    foreign_clock.advance(std::time::Duration::from_secs(3_600));
    let foreign_drive = foreign.scheduler.drive_context();
    let foreign_vm_clock = dreamvm_timer::current_vm_clock()
        .expect("foreign scheduler drive installs its paired VM clock");
    let foreign_virtual_clock = dreamvm_timer::snapshot_virtual_clock()
        .expect("foreign scheduler drive installs its virtual clock");

    target
        .scheduler
        .terminate_process(&dead, ExitReason::Normal);

    assert_eq!(
        target.scheduler.time_until_next_timer(),
        Some(std::time::Duration::ZERO),
        "ordinary owner-exit retry is due on the target's frozen VM clock",
    );
    assert!(
        Arc::ptr_eq(
            &foreign_vm_clock,
            &dreamvm_timer::current_vm_clock().expect("foreign VM clock is restored"),
        ),
        "the target termination scope restores the foreign VM clock",
    );
    assert!(
        Arc::ptr_eq(
            &foreign_virtual_clock,
            &dreamvm_timer::snapshot_virtual_clock().expect("foreign virtual clock is restored"),
        ),
        "the target termination scope restores the foreign virtual clock",
    );

    drop(foreign_drive);
    target.drive_until_retired(&dead);
}

#[test]
fn send_opcode_routes_live_pid_and_silently_drops_dead_pid() {
    let message = tuple([atom("compound"), tuple([atom("nested"), atom("value")])]);
    let mut scenario = Scenario::new();
    let receiver = scenario.waiting_receiver();
    let sender = scenario.spawn("bang", &[EtfTerm::Pid(receiver.to_erly()), message.clone()]);
    assert_eq!(returned(scenario.drive_until_completion(&sender)), message);
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        tuple([atom("compound"), tuple([atom("nested"), atom("value")])]),
    );

    let mut scenario = Scenario::new();
    let dead = scenario.resident();
    scenario.terminate_and_retire(&dead, ExitReason::Normal);
    let sender = scenario.spawn(
        "bang",
        &[EtfTerm::Pid(dead.to_erly()), atom("dead_message")],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("dead_message"),
    );
}

#[test]
fn erlang_send_call_ext_and_call_ext_only_route_live_and_dead_pids() {
    let message = tuple([atom("compound"), tuple([atom("nested"), atom("value")])]);
    let mut scenario = Scenario::new();
    let receiver = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "call_send",
        &[EtfTerm::Pid(receiver.to_erly()), message.clone()],
    );
    assert_eq!(returned(scenario.drive_until_completion(&sender)), message);
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        tuple([atom("compound"), tuple([atom("nested"), atom("value")])]),
    );

    let dead = scenario.resident();
    scenario.terminate_and_retire(&dead, ExitReason::Normal);
    let sender = scenario.spawn(
        "call_send",
        &[EtfTerm::Pid(dead.to_erly()), atom("dead_message")],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("dead_message"),
    );

    let receiver = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "call_send_nontail",
        &[EtfTerm::Pid(receiver.to_erly()), atom("nontail_message")],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        tuple([atom("returned"), atom("nontail_message")]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        atom("nontail_message"),
    );
}

#[test]
fn erlang_send3_call_shapes_route_local_and_noconnect_destinations() {
    let mut scenario = Scenario::new();
    let receiver = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "call_send3",
        &[
            EtfTerm::Pid(receiver.to_erly()),
            atom("send3_live"),
            EtfTerm::Nil,
        ],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("ok")
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        atom("send3_live"),
    );

    let receiver = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "call_send3_nontail",
        &[
            EtfTerm::Pid(receiver.to_erly()),
            atom("send3_nontail"),
            list([atom("nosuspend")]),
        ],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        tuple([atom("returned"), atom("ok")]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        atom("send3_nontail"),
    );

    let dead = scenario.resident();
    scenario.terminate_and_retire(&dead, ExitReason::Normal);
    let sender = scenario.spawn(
        "call_send3",
        &[
            EtfTerm::Pid(dead.to_erly()),
            atom("send3_dead"),
            list([atom("noconnect"), atom("noconnect")]),
        ],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("ok")
    );
    let dead_sends = scenario.scheduler.dist_outbox().take_sends();
    assert!(
        dead_sends.is_empty(),
        "selected send to a dead local pid has no distribution side effect",
    );

    let remote = tuple([
        atom("selected_send3_remote"),
        atom("selected_send3_peer@127.0.0.1"),
    ]);
    let sender = scenario.spawn(
        "call_send3",
        &[remote, atom("remote_noconnect"), list([atom("noconnect")])],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("noconnect"),
    );
    let sends = scenario.scheduler.dist_outbox().take_sends();
    assert!(
        sends.is_empty(),
        "noconnect returns before any distribution side effect",
    );
}

#[test]
fn send3_options_and_priority_alias_order_match_pinned_otp() {
    let mut scenario = Scenario::new();

    let priority_alias = scenario
        .scheduler
        .vm_identity_domain()
        .mint_ref([443, 0, 0])
        .expect("mint selected priority alias");

    let sender = scenario.spawn(
        "send3_matrix",
        &[EtfTerm::Reference(priority_alias.to_erly())],
    );
    assert!(scenario.scheduler.test_with_resident_ops(|residents| {
        residents.insert_priority_alias(priority_alias, sender.clone())
    }));

    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        tuple([
            atom("ok"),
            atom("empty_options"),
            atom("ok"),
            atom("duplicate_options"),
            atom("badarg"),
            atom("badarg"),
            atom("noconnect"),
            atom("ok"),
            list([
                atom("priority_message"),
                atom("ordinary_before"),
                atom("ordinary_after"),
            ]),
        ]),
    );
}

#[test]
fn off_vm_alias_messages_retain_reply_mode_and_channel_completion() {
    use dreamvm_node_substrate::{HostOp, SelectedHostSendSource, SendDest};
    use dreamvm_process::CompletionSender;
    use std::sync::Mutex;

    let beam = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Parent=self(), Results=lists:map(fun(Options) -> Owner=spawn(fun() -> Result={FIXTURE}:off_vm_alias_owner(Parent,Options), Parent!{{result,Result}} end), receive Alias when is_reference(Alias) -> Alias!first_alias_message, Alias!second_alias_message, Owner!sentinel end, receive {{result,Result}} -> Result after 1000 -> erlang:error(timeout) end end, [[reply],[reply,explicit_unalias]]), io:format(\"~0p\",[Results]), halt().",
        beam.display(),
    );
    let otp = Command::new("mise")
        .args(["exec", "--", "erl", "+S", "1", "-noshell", "-eval", &eval])
        .output()
        .expect("run pinned OTP alias admission fixture");
    assert!(
        otp.status.success(),
        "pinned OTP alias fixture failed: {}",
        String::from_utf8_lossy(&otp.stderr)
    );
    assert_eq!(
        String::from_utf8(otp.stdout).expect("OTP result UTF-8"),
        "[{first_alias_message,sentinel},{first_alias_message,second_alias_message}]"
    );

    for options in [
        list([atom("reply")]),
        list([atom("reply"), atom("explicit_unalias")]),
    ] {
        let reply_mode = options == list([atom("reply")]);
        let mut scenario = Scenario::new();
        let observer = scenario
            .scheduler
            .eval_handle()
            .mint_alias()
            .expect("mint observer channel alias");
        let observed = Arc::new(Mutex::new(None));
        let observed_reply = Arc::clone(&observed);
        assert!(scenario.scheduler.test_insert_channel_alias(
            observer.clone(),
            CompletionSender::new_owned(move |value| {
                *observed_reply.lock().expect("observer result lock") =
                    Some(dreamvm_etf::owned_to_etf(value).expect("observer alias projects to ETF"));
            })
        ));
        let owner = scenario.spawn(
            "off_vm_alias_owner",
            &[EtfTerm::Reference(observer.to_erly()), options],
        );
        scenario.drive_until_status(&owner, ProcessStatus::Waiting);
        let observed_alias = observed
            .lock()
            .expect("observer result lock")
            .take()
            .expect("production alias reached observer");
        let EtfTerm::Reference(reference) = &observed_alias else {
            panic!("alias/1 must publish a reference");
        };
        let alias = scenario
            .scheduler
            .vm_identity_domain()
            .classify_ref(reference.clone(), None)
            .expect("import the observed local alias");
        let sender = scenario.resident();
        let enqueue = |scheduler: &Scheduler, destination, value| {
            scheduler
                .host_op_sender()
                .send(HostOp::OffVmSendSource {
                    from: sender.clone(),
                    dest: destination,
                    source: SelectedHostSendSource::from_etf(
                        &value,
                        scheduler.vm_identity_domain(),
                    )
                    .expect("prepare exact host source"),
                })
                .expect("queue selected off-VM send");
        };
        enqueue(
            &scenario.scheduler,
            SendDest::LocalAliasRef {
                alias_ref: alias.clone(),
            },
            atom("first_alias_message"),
        );
        enqueue(
            &scenario.scheduler,
            SendDest::AliasRef { alias_ref: alias },
            atom("second_alias_message"),
        );
        enqueue(
            &scenario.scheduler,
            SendDest::LocalPid(owner.clone()),
            atom("sentinel"),
        );
        assert_eq!(
            returned(scenario.drive_until_completion(&owner)),
            tuple([
                atom("first_alias_message"),
                atom(if reply_mode {
                    "sentinel"
                } else {
                    "second_alias_message"
                }),
            ])
        );
        assert!(
            scenario
                .scheduler
                .test_take_channel_alias(&observer)
                .is_none(),
            "the observer channel completes exactly once"
        );
    }

    let mut scenario = Scenario::new();
    let alias = scenario
        .scheduler
        .eval_handle()
        .mint_alias()
        .expect("mint direct channel alias");
    let values = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&values);
    assert!(scenario.scheduler.test_insert_channel_alias(
        alias.clone(),
        CompletionSender::new_owned(move |value| {
            captured
                .lock()
                .expect("channel values lock")
                .push(dreamvm_etf::owned_to_etf(value).expect("channel message projects to ETF"));
        })
    ));
    let sender = scenario.resident();
    for value in ["first_channel_message", "second_channel_message"] {
        scenario
            .scheduler
            .host_op_sender()
            .send(HostOp::OffVmSendSource {
                from: sender.clone(),
                dest: SendDest::LocalAliasRef {
                    alias_ref: alias.clone(),
                },
                source: SelectedHostSendSource::from_etf(
                    &atom(value),
                    scenario.scheduler.vm_identity_domain(),
                )
                .expect("prepare channel source"),
            })
            .expect("queue exact channel source");
    }
    for _ in 0..64 {
        let _ = scenario.scheduler.run_one();
    }
    assert_eq!(
        *values.lock().expect("channel values lock"),
        vec![atom("first_channel_message")]
    );
    assert!(scenario.scheduler.test_take_channel_alias(&alias).is_none());
}

#[test]
fn local_alias_live_and_expired_paths_match_otp() {
    let mut scenario = Scenario::new();
    let receiver = scenario.waiting_receiver();
    let alias = scenario
        .scheduler
        .vm_identity_domain()
        .mint_ref([441, 0, 0])
        .expect("mint local alias");
    assert!(scenario.scheduler.test_with_resident_ops(|residents| {
        residents.insert_alias(alias.clone(), receiver.clone())
    }));
    let sender = scenario.spawn(
        "bang",
        &[EtfTerm::Reference(alias.to_erly()), atom("active_alias")],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("active_alias"),
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident_ops(|residents| residents.resolve_alias(&alias)),
        Some(receiver.clone()),
        "an ordinary process alias remains active after a successful send",
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        atom("active_alias"),
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident_ops(|residents| residents.resolve_alias(&alias)),
        None,
        "owner exit creates the expired-alias state",
    );
    let sender = scenario.spawn(
        "bang",
        &[EtfTerm::Reference(alias.to_erly()), atom("expired_alias")],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("expired_alias"),
    );
}

#[test]
fn registered_process_and_tuple_target_matrix_matches_otp() {
    let mut scenario = Scenario::new();
    let bare_receiver = scenario.waiting_receiver();
    let bare_name = scenario.register_process("selected_send_bare_live", &bare_receiver);
    let sender = scenario.spawn("bang", &[EtfTerm::Atom(bare_name), atom("bare_live")]);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("bare_live")
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&bare_receiver)),
        atom("bare_live")
    );

    let sender = scenario.spawn(
        "bang",
        &[atom("selected_send_bare_missing"), atom("missing")],
    );
    assert_badarg(scenario.drive_until_completion(&sender));

    let tuple_receiver = scenario.waiting_receiver();
    let tuple_name = scenario.register_process("selected_send_tuple_live", &tuple_receiver);
    let local_node = scenario.local_node();
    let local_target = tuple([EtfTerm::Atom(tuple_name), EtfTerm::Atom(local_node.clone())]);
    let sender = scenario.spawn("bang", &[local_target, atom("tuple_live")]);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("tuple_live")
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&tuple_receiver)),
        atom("tuple_live")
    );

    let missing = tuple([
        atom("selected_send_tuple_missing"),
        EtfTerm::Atom(local_node),
    ]);
    let sender = scenario.spawn("bang", &[missing, atom("tuple_missing")]);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("tuple_missing"),
    );
}

#[test]
fn malformed_destinations_raise_badarg() {
    for target in [
        EtfTerm::SmallInteger(17),
        tuple([atom("selected_send_bad_tuple"), EtfTerm::SmallInteger(7)]),
        tuple([atom("too"), atom("many"), atom("fields")]),
    ] {
        let mut scenario = Scenario::new();
        let sender = scenario.spawn("bang", &[target, atom("malformed")]);
        assert_badarg(scenario.drive_until_completion(&sender));
    }
}

#[test]
fn magic_ref_unknown_target_drops_and_returns_the_message() {
    let mut scenario = Scenario::new();
    let sender = scenario.spawn("magic_ref_bang", &[atom("magic_drop")]);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("magic_drop"),
    );
    assert!(scenario.scheduler.dist_outbox().take_sends().is_empty());
}

#[test]
fn remote_reference_and_registered_tuple_keep_exact_dist_targets_and_payloads() {
    let mut scenario = Scenario::new();
    let remote_node = Atom::known("selected_send_peer@127.0.0.1");
    let remote_ref = erly_symbols::Ref::new(remote_node.clone(), 7, &[811, 0, 0])
        .expect("valid external reference");
    let alias_message = tuple([atom("remote_alias"), atom("payload")]);
    let sender = scenario.spawn(
        "bang",
        &[
            EtfTerm::Reference(remote_ref.clone()),
            alias_message.clone(),
        ],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        alias_message,
    );
    let sends = scenario.scheduler.dist_outbox().take_sends();
    assert_eq!(sends.len(), 1);

    {
        let (target, _, payload) = sends.into_iter().next().unwrap().into_parts();
        assert!(matches!(
            target,
            DistSendTarget::AliasRef { alias, priority: false } if alias.to_erly() == remote_ref
        ));
        let (message, token) = payload.into_owned_parts();
        assert!(token.is_none());
        assert_eq!(
            dreamvm_etf::owned_to_etf(message).expect("selected dist payload ETF"),
            tuple([atom("remote_alias"), atom("payload")]),
        );
    }

    let remote_target = tuple([
        atom("selected_send_remote"),
        EtfTerm::Atom(remote_node.clone()),
    ]);
    let sender = scenario.spawn("bang", &[remote_target, atom("remote_registered")]);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("remote_registered"),
    );
    let sends = scenario.scheduler.dist_outbox().take_sends();
    assert_eq!(sends.len(), 1);
    assert!(matches!(
        sends[0].target(),
        DistSendTarget::RegName {
            name,
            node,
            priority: false,
        }
            if name.atom().as_str() == "selected_send_remote"
                && node.atom() == &remote_node
    ));
}

#[test]

fn ordinary_trace_keeps_authored_target_and_only_dead_pid_uses_nonexisting_operation() {
    let message = atom("traced_message");

    let mut scenario = Scenario::new();
    let dead = scenario.resident();
    scenario.terminate_and_retire(&dead, ExitReason::Normal);
    let tracer = scenario.waiting_receiver();
    let sender = scenario.spawn("bang", &[EtfTerm::Pid(dead.to_erly()), message.clone()]);
    scenario.install_send_trace(&sender, &tracer);
    assert_eq!(returned(scenario.drive_until_completion(&sender)), message,);
    assert_eq!(
        returned(scenario.drive_until_completion(&tracer)),
        tuple([
            atom("trace"),
            EtfTerm::Pid(sender.to_erly()),
            atom("send_to_non_existing_process"),
            atom("traced_message"),
            EtfTerm::Pid(dead.to_erly()),
        ]),
    );

    let mut scenario = Scenario::new();
    let alias_owner = scenario.resident();
    let alias = scenario
        .scheduler
        .vm_identity_domain()
        .mint_ref([442, 0, 0])
        .expect("mint expiring alias");
    assert!(scenario.scheduler.test_with_resident_ops(|residents| {
        residents.insert_alias(alias.clone(), alias_owner.clone())
    }));
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident_ops(|residents| residents.remove_alias(&alias)),
        Some(alias_owner),
    );
    let tracer = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "bang",
        &[
            EtfTerm::Reference(alias.to_erly()),
            atom("expired_alias_trace"),
        ],
    );
    scenario.install_send_trace(&sender, &tracer);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("expired_alias_trace"),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&tracer)),
        tuple([
            atom("trace"),
            EtfTerm::Pid(sender.to_erly()),
            atom("send"),
            atom("expired_alias_trace"),
            EtfTerm::Reference(alias.to_erly()),
        ]),
        "an expired alias traces the authored reference as an ordinary send",
    );

    let mut scenario = Scenario::new();
    let local_node = scenario.local_node();
    let authored = tuple([
        atom("selected_send_trace_missing"),
        EtfTerm::Atom(local_node),
    ]);
    let tracer = scenario.waiting_receiver();
    let sender = scenario.spawn("bang", &[authored.clone(), atom("tuple_drop_trace")]);
    scenario.install_send_trace(&sender, &tracer);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("tuple_drop_trace"),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&tracer)),
        tuple([
            atom("trace"),
            EtfTerm::Pid(sender.to_erly()),
            atom("send"),
            atom("tuple_drop_trace"),
            authored,
        ]),
        "a missing local tuple keeps its authored tuple in the ordinary event",
    );
}

#[test]

fn invalid_send_trace_order_matches_pinned_otp_classification() {
    let mut scenario = Scenario::new();
    let tracer = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "bang",
        &[
            atom("selected_send_trace_missing_atom"),
            atom("missing_atom"),
        ],
    );
    scenario.install_send_trace(&sender, &tracer);
    assert_badarg(scenario.drive_until_completion(&sender));
    assert_eq!(
        returned(scenario.drive_until_completion(&tracer)),
        tuple([
            atom("trace"),
            EtfTerm::Pid(sender.to_erly()),
            atom("send"),
            atom("missing_atom"),
            atom("selected_send_trace_missing_atom"),
        ]),
        "a missing bare name traces before badarg",
    );

    let mut scenario = Scenario::new();
    let tracer = scenario.waiting_receiver();
    let malformed = tuple([atom("selected_send_bad_tuple"), EtfTerm::SmallInteger(7)]);
    let sender = scenario.spawn("bang", &[malformed, atom("malformed_tuple")]);
    scenario.install_send_trace(&sender, &tracer);
    assert_badarg(scenario.drive_until_completion(&sender));
    assert!(
        scenario
            .scheduler
            .test_with_resident(&tracer, |process| process.inbox.message_len())
            == Some(0),
        "a malformed registered tuple rejects before ordinary tracing",
    );

    let mut scenario = Scenario::new();
    let tracer = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "bang",
        &[EtfTerm::SmallInteger(17), atom("unsupported_integer")],
    );
    scenario.install_send_trace(&sender, &tracer);
    assert_badarg(scenario.drive_until_completion(&sender));
    assert_eq!(
        returned(scenario.drive_until_completion(&tracer)),
        tuple([
            atom("trace"),
            EtfTerm::Pid(sender.to_erly()),
            atom("send"),
            atom("unsupported_integer"),
            EtfTerm::SmallInteger(17),
        ]),
        "an unsupported non-tuple target traces its authored value before badarg",
    );
}

#[test]

fn send3_bad_options_reject_before_trace_or_seq_advance() {
    for bad_options in [
        list([atom("bogus")]),
        improper_list([atom("noconnect")], atom("tail")),
    ] {
        let mut scenario = Scenario::new();
        let receiver = scenario.waiting_receiver();
        let seq_tracer = scenario.waiting_receiver();
        *scenario
            .scheduler
            .vm_registries()
            .system_seq_tracer
            .write()
            .expect("system seq tracer registry") = Some(seq_tracer.clone());
        let ordinary_tracer = scenario.waiting_receiver();
        let sender = scenario.spawn(
            "send3_badopt_then_live_after_receive",
            &[EtfTerm::Pid(receiver.to_erly()), bad_options],
        );
        scenario.install_send_trace(&sender, &ordinary_tracer);
        scenario.deliver_tokenized_go(&sender);

        assert_eq!(
            returned(scenario.drive_until_completion(&sender)),
            tuple([atom("badarg"), atom("live_after_badopt")]),
        );
        assert_eq!(
            returned(scenario.drive_until_completion(&receiver)),
            atom("live_after_badopt"),
        );
        assert_eq!(
            returned(scenario.drive_until_completion(&ordinary_tracer)),
            tuple([
                atom("trace"),
                EtfTerm::Pid(sender.to_erly()),
                atom("send"),
                atom("live_after_badopt"),
                EtfTerm::Pid(receiver.to_erly()),
            ]),
            "only the valid follow-up send emits an ordinary event",
        );
        assert_eq!(
            returned(scenario.drive_until_completion(&seq_tracer)),
            seq_send_event(
                &sender,
                EtfTerm::Pid(receiver.to_erly()),
                atom("live_after_badopt"),
                0,
                1,
            ),
            "only the valid follow-up send advances the sequential clock",
        );
    }
}

#[test]

fn send3_remote_noconnect_has_no_trace_seq_or_distribution_effect() {
    let mut scenario = Scenario::new();
    let receiver = scenario.waiting_receiver();
    let seq_tracer = scenario.waiting_receiver();
    *scenario
        .scheduler
        .vm_registries()
        .system_seq_tracer
        .write()
        .expect("system seq tracer registry") = Some(seq_tracer.clone());
    let ordinary_tracer = scenario.waiting_receiver();
    let remote = tuple([
        atom("selected_send3_remote"),
        atom("selected_send3_peer@127.0.0.1"),
    ]);
    let sender = scenario.spawn(
        "send3_noconnect_then_live_after_receive",
        &[remote, EtfTerm::Pid(receiver.to_erly())],
    );
    scenario.install_send_trace(&sender, &ordinary_tracer);
    scenario.deliver_tokenized_go(&sender);

    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        tuple([atom("noconnect"), atom("live_after_noconnect")]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        atom("live_after_noconnect"),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&ordinary_tracer)),
        tuple([
            atom("trace"),
            EtfTerm::Pid(sender.to_erly()),
            atom("send"),
            atom("live_after_noconnect"),
            EtfTerm::Pid(receiver.to_erly()),
        ]),
        "the unconnected remote target emits no ordinary send event",
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&seq_tracer)),
        seq_send_event(
            &sender,
            EtfTerm::Pid(receiver.to_erly()),
            atom("live_after_noconnect"),
            0,
            1,
        ),
        "the unconnected remote target neither emits nor advances sequential trace",
    );
    assert!(scenario.scheduler.dist_outbox().take_sends().is_empty());
}

#[test]

fn sequential_trace_preserves_alias_and_exact_drop_advance_rules() {
    let mut scenario = Scenario::new();
    let receiver = scenario.waiting_receiver();
    let alias = scenario
        .scheduler
        .vm_identity_domain()
        .mint_process_alias(&receiver)
        .expect("mint active seq alias");
    assert!(scenario.scheduler.test_with_resident_ops(|residents| {
        residents.insert_alias(alias.clone(), receiver.clone())
    }));
    let seq_tracer = scenario.waiting_receiver();
    *scenario
        .scheduler
        .vm_registries()
        .system_seq_tracer
        .write()
        .expect("system seq tracer registry") = Some(seq_tracer.clone());
    let ordinary_tracer = scenario.waiting_receiver();
    let sender = scenario.spawn(
        "bang_after_receive",
        &[
            EtfTerm::Reference(alias.to_erly()),
            atom("resolved_alias_seq"),
        ],
    );
    scenario.install_send_trace(&sender, &ordinary_tracer);
    scenario.deliver_tokenized_go(&sender);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        atom("resolved_alias_seq"),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&ordinary_tracer)),
        tuple([
            atom("trace"),
            EtfTerm::Pid(sender.to_erly()),
            atom("send"),
            atom("resolved_alias_seq"),
            EtfTerm::Reference(alias.to_erly()),
        ]),
        "ordinary tracing keeps the authored alias",
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&seq_tracer)),
        seq_send_event(
            &sender,
            EtfTerm::Reference(alias.to_erly()),
            atom("resolved_alias_seq"),
            0,
            1,
        ),
        "sequential SEND keeps the authored active alias",
    );

    let mut scenario = Scenario::new();
    let dead = scenario.resident();
    scenario.terminate_and_retire(&dead, ExitReason::Normal);
    let receiver = scenario.waiting_receiver();
    let seq_tracer = scenario.waiting_receiver();
    *scenario
        .scheduler
        .vm_registries()
        .system_seq_tracer
        .write()
        .expect("system seq tracer registry") = Some(seq_tracer.clone());
    let sender = scenario.spawn(
        "bang_pair_after_receive",
        &[
            EtfTerm::Pid(dead.to_erly()),
            atom("dead_seq"),
            EtfTerm::Pid(receiver.to_erly()),
        ],
    );
    scenario.deliver_tokenized_go(&sender);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        tuple([atom("dead_seq"), atom("selected_send_final")]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&seq_tracer)),
        seq_send_event(
            &sender,
            EtfTerm::Pid(receiver.to_erly()),
            atom("selected_send_final"),
            0,
            1,
        ),
        "the next live send stays at serial 1 because the dead PID neither emits nor advances",
    );

    let mut scenario = Scenario::new();
    let local_node = scenario.local_node();
    let receiver = scenario.waiting_receiver();
    let seq_tracer = scenario.waiting_receiver();
    *scenario
        .scheduler
        .vm_registries()
        .system_seq_tracer
        .write()
        .expect("system seq tracer registry") = Some(seq_tracer.clone());
    let sender = scenario.spawn(
        "bang_pair_after_receive",
        &[
            tuple([
                atom("selected_send_tuple_missing"),
                EtfTerm::Atom(local_node),
            ]),
            atom("tuple_seq"),
            EtfTerm::Pid(receiver.to_erly()),
        ],
    );
    scenario.deliver_tokenized_go(&sender);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        tuple([atom("tuple_seq"), atom("selected_send_final")]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&seq_tracer)),
        seq_send_event(
            &sender,
            EtfTerm::Pid(receiver.to_erly()),
            atom("selected_send_final"),
            0,
            1,
        ),
        "the next live send stays at serial 1 because the missing local tuple neither emits nor advances",
    );

    let mut scenario = Scenario::new();
    let owner = scenario.resident();
    let expired = scenario
        .scheduler
        .vm_identity_domain()
        .mint_process_alias(&owner)
        .expect("mint expired seq alias");
    assert!(scenario.scheduler.test_with_resident_ops(|residents| {
        residents.insert_alias(expired.clone(), owner.clone())
    }));
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident_ops(|residents| residents.remove_alias(&expired)),
        Some(owner),
    );
    let receiver = scenario.waiting_receiver();
    let seq_tracer = scenario.spawn("receive_two", &[]);
    scenario.drive_until_status(&seq_tracer, ProcessStatus::Waiting);
    *scenario
        .scheduler
        .vm_registries()
        .system_seq_tracer
        .write()
        .expect("system seq tracer registry") = Some(seq_tracer.clone());
    let sender = scenario.spawn(
        "bang_pair_after_receive",
        &[
            EtfTerm::Reference(expired.to_erly()),
            atom("expired_alias_seq"),
            EtfTerm::Pid(receiver.to_erly()),
        ],
    );
    scenario.deliver_tokenized_go(&sender);
    assert_eq!(
        returned(scenario.drive_until_completion(&sender)),
        tuple([atom("expired_alias_seq"), atom("selected_send_final")]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&seq_tracer)),
        tuple([
            seq_send_event(
                &sender,
                EtfTerm::Reference(expired.to_erly()),
                atom("expired_alias_seq"),
                0,
                1,
            ),
            seq_send_event(
                &sender,
                EtfTerm::Pid(receiver.to_erly()),
                atom("selected_send_final"),
                0,
                2,
            ),
        ]),
        "an expired alias drops its payload but advances the sender clock before the next live send",
    );
}

#[cfg(unix)]
#[test]
fn local_registered_tuple_port_uses_the_port_terminal() {
    use dreamvm_port::PortConfig;

    let runtime = tokio::runtime::Runtime::new().expect("create port test runtime");
    let _runtime_guard = runtime.enter();
    let mut scenario = Scenario::new();
    let port_owner = scenario.resident();
    let config = PortConfig {
        program: "/bin/cat".to_string(),
        binary_mode: true,
        ..PortConfig::default()
    };
    let port = scenario
        .scheduler
        .port_table_mut()
        .open_port(
            &config,
            port_owner.clone(),
            &tokio::runtime::Handle::current(),
        )
        .expect("open local cat port");
    let name = Atom::known("selected_send_tuple_port");
    let name_index = scenario
        .scheduler
        .atom_table()
        .intern(name.as_str())
        .expect("intern port name");
    scenario
        .scheduler
        .test_with_resident_ops(|residents| residents.register_port(name_index, port.clone()))
        .expect("register local port");
    let node = scenario.local_node();
    // OTP io.c requires the command envelope PID to be the connected owner.
    // Keep that owner alive while the separate sender returns normally.
    let sender = scenario.spawn(
        "bang",
        &[
            tuple([EtfTerm::Atom(name), EtfTerm::Atom(node)]),
            tuple([
                EtfTerm::Pid(port_owner.to_erly()),
                tuple([atom("command"), EtfTerm::Binary(b"port payload".to_vec())]),
            ]),
        ],
    );
    let result = returned(scenario.drive_until_completion(&sender));
    assert!(
        matches!(result,
            EtfTerm::Tuple(ref fields)
                if fields.len() == 2
                    && fields[0] == EtfTerm::Pid(port_owner.to_erly())
                    && matches!(&fields[1], EtfTerm::Tuple(command)
                        if command.len() == 2
                            && command[0] == atom("command")
                            && command[1] == EtfTerm::Binary(b"port payload".to_vec()))),
        "the local tuple port returns the exact sent command: {result:?}",
    );
    assert!(
        scenario
            .scheduler
            .port_table_mut()
            .port_ids()
            .any(|candidate| candidate == port),
        "valid command reaches the live port without retiring it",
    );
}
