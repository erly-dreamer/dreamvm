#![cfg(feature = "beam")]

//! Real-BEAM oracle for selected cross-scheduler `process_info/2` transport.
//!
//! Every process in these tests executes the pinned-OTP fixture. Rust fixes
//! the two scheduler homes and controls which owner runs next, but it does not
//! construct an interpreter program. Target requests, requester traps, and
//! ordinary suffixes travel through the production BEAM BIF and ingress paths.
//! The trapped and fatal continuation cases each inject one production exit
//! signal because selected `exit/2` remains outside this cut.
//!
//! OTP 29.0.5 authorities:
//!
//! - `erl_bif_info.c:1658-1687` reports `waiting` while a receive-parked
//!   process only runs to serve its process-info signal;
//! - `erl_proc_sig_queue.c:5316-5433` serves exactly the accepted request and
//!   routes its reply to the caller;
//! - `erl_proc_sig_queue.c:6292-6342` preserves same-sender signal order, so
//!   request then kill observes the target and kill then request does not.

use std::collections::HashMap;
#[cfg(feature = "test-observability")]
use std::future::Future;
#[cfg(feature = "test-observability")]
use std::pin::Pin;
use std::process::Command;
#[cfg(feature = "test-observability")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(feature = "test-observability")]
use std::task::{Context, Poll};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::BifVisibility;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_code_server::ActivatedExecutionModule;
#[cfg(feature = "test-observability")]
use dreamvm_error::{
    Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeFailureKind, ResumeRecipe,
    TrapCompletion, TrapFuture,
};
use dreamvm_ir::{DreamModule, Instruction, lower};
#[cfg(feature = "test-observability")]
use dreamvm_process::ProcessPriority;
use dreamvm_process::{ProcessExecutionRootKind, ProcessStatus, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason, SchedulerRunError, SchedulerSet};
#[cfg(feature = "test-observability")]
use dreamvm_term::RegionSetTermBuildRejection;
use dreamvm_term::{
    BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid,
    Port as DreamPort, VmIdentityDomain,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const CALLER_HOME: usize = 0;
const TARGET_HOME: usize = 1;
const DRIVE_BUDGET: usize = 4_000;
const FIXTURE: &str = "process_info_selected_transport";

#[test]
fn snapshot_stack_capture_matches_pinned_otp() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP installation is available");
    otp.require_canonical_beam()
        .expect("the process-info oracle must be C BEAM");
    let erl = otp.executable("erl").expect("pinned erl executable");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let scratch = std::env::var_os("TMPDIR")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir() && !path.starts_with("/tmp"))
        .expect("Cargo must provide an on-disk, non-tmpfs TMPDIR");
    let eval = format!(
        r#"
        {{module,process_info_selected_transport}} = code:load_abs("{}"),
        Parent = self(),
        Target = spawn(process_info_selected_transport, snapshot_stack_target,
                       [Parent, 0]),
        receive {{snapshot_ready, Target, []}} -> ok
        after 5000 -> erlang:error(snapshot_ready_timeout) end,
        Expected = [
            {{process_info_selected_transport, snapshot_target_loop, 2}},
            {{process_info_selected_transport, snapshot_capture_7, 2}},
            {{process_info_selected_transport, snapshot_capture_6, 2}},
            {{process_info_selected_transport, snapshot_capture_5, 2}},
            {{process_info_selected_transport, snapshot_capture_4, 2}},
            {{process_info_selected_transport, snapshot_capture_3, 2}},
            {{process_info_selected_transport, snapshot_capture_2, 2}},
            {{process_info_selected_transport, snapshot_capture_1, 2}}
        ],
        Wait = fun Poll(0) -> erlang:error(snapshot_capture_timeout);
                     Poll(Attempts) ->
                         case erlang:process_info(Target, [status, current_stacktrace]) of
                             [{{status, waiting}}, {{current_stacktrace, Stack}}] ->
                                 case [{{M, F, A}} || {{M, F, A, _}} <- Stack] of
                                     Expected -> Stack;
                                     _ -> receive after 1 -> Poll(Attempts - 1) end
                                 end;
                             undefined -> erlang:error(snapshot_target_died);
                             _ -> receive after 1 -> Poll(Attempts - 1) end
                         end
                 end,
        Stack = Wait(5000),
        {{backtrace, Backtrace}} = erlang:process_info(Target, backtrace),
        true = lists:all(
            fun(Marker) -> binary:match(Backtrace, Marker) =/= nomatch end,
            [<<"process_info_selected_transport:snapshot_target_loop/2">>,
             <<"process_info_selected_transport:snapshot_capture_1/2">>,
             <<"process_info_selected_transport:snapshot_capture_2/2">>,
             <<"process_info_selected_transport:snapshot_capture_3/2">>,
             <<"process_info_selected_transport:snapshot_capture_4/2">>,
             <<"process_info_selected_transport:snapshot_capture_5/2">>,
             <<"process_info_selected_transport:snapshot_capture_6/2">>,
             <<"process_info_selected_transport:snapshot_capture_7/2">>]),
        Target ! {{snapshot_stop, Parent}},
        receive {{snapshot_stopped, Target}} -> ok
        after 5000 -> erlang:error(snapshot_stop_timeout) end,
        io:format("F20_OTP_CAPTURE_PASS~n"),
        halt(0).
        "#,
        fixture.display(),
    );
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(erl)
        .args([
            "-noinput",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "+S",
            "1:1",
            "-eval",
        ])
        .arg(eval)
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", otp.root().join("bin").display()),
        )
        .env("HOME", &scratch)
        .env("TMPDIR", &scratch)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .current_dir(&scratch)
        .output()
        .expect("run pinned OTP selected process-info probe");
    assert!(
        output.status.success(),
        "pinned OTP selected process-info probe failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        output.stdout, b"F20_OTP_CAPTURE_PASS\n",
        "OTP probe must validate the exact frame chain and all backtrace markers"
    );
}

type LocalPidKey = (u32, u32);
type Placement = Arc<Mutex<HashMap<LocalPidKey, usize>>>;

#[cfg(feature = "test-observability")]
struct HostilePendingTrap {
    dropped: Arc<AtomicBool>,
}

#[cfg(feature = "test-observability")]
impl Future for HostilePendingTrap {
    type Output = TrapCompletion;

    fn poll(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Self::Output> {
        Poll::Pending
    }
}

#[cfg(feature = "test-observability")]
impl Drop for HostilePendingTrap {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
        panic!("hostile refused trap future drop");
    }
}

#[cfg(feature = "test-observability")]
fn hostile_pending_trap(dropped: Arc<AtomicBool>) -> TrapFuture {
    Box::pin(HostilePendingTrap { dropped })
}

#[cfg(feature = "test-observability")]
struct UnattemptedTrapRecipe;

#[cfg(feature = "test-observability")]
impl ResumeRecipe for UnattemptedTrapRecipe {
    fn resume(
        self: Box<Self>,
        _context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        Err(ResumeFailure::new(ResumeFailureKind::Build, false))
    }
}

#[cfg(feature = "test-observability")]
struct CommitThenPanicTrapRecipe;

#[cfg(feature = "test-observability")]
impl ResumeRecipe for CommitThenPanicTrapRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let _committed = context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let value = builder.atom(Atom::known("committed_before_panic"))?;
            builder.select_result(value)
        })?;
        panic!("resume recipe panicked after committing its return")
    }
}

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the deterministic placement table only contains local pids")
}

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atoms are ASCII"))
}

fn atom_list(names: &[&str]) -> EtfTerm {
    EtfTerm::List {
        elements: names.iter().map(|name| atom(name)).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    for (module, function, arity) in [
        ("erlang", "process_info", 2),
        ("erts_internal", "request_system_task", 3),
    ] {
        let module = Atom::from_utf8(module.as_bytes()).expect("selected process BIF module atom");
        let function =
            Atom::from_utf8(function.as_bytes()).expect("selected process BIF function atom");
        assert!(
            table
                .resolve_process_bif_index(&module, &function, arity)
                .is_some(),
            "the fixture target {module}:{function}/{arity} must retain its real process-BIF row",
        );
    }
    // Runtime support modules call these non-target predicates and arithmetic
    // rows while lowering their IO and distribution-controller processes.
    // Keep the fail-closed stand-ins deliberately narrower than the
    // ProcessBIFs this oracle exercises.
    let missing = [
        ("erlang", "is_pid", 1),
        ("erlang", "-", 2),
        ("erlang", "+", 2),
    ]
    .into_iter()
    .filter(|&(module, function, arity)| {
        let module = Atom::from_utf8(module.as_bytes()).expect("canonical module atom");
        let function = Atom::from_utf8(function.as_bytes()).expect("canonical function atom");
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
        cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    })
    .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

fn lower_fixture(bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_info_selected_transport",
    ))
    .expect("parse process_info_selected_transport.beam");
    lower(&repr, bifs).expect("lower process-info transport fixture")
}

fn activate_erlang_wrappers(scheduler: &mut Scheduler) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("parse committed pinned erlang wrappers");
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower public erlang wrappers");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate public erlang wrappers for Port fixture");
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is an atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn assert_direct_process_info_call_sites() {
    let bifs = fixture_bif_table();
    let process_info = bifs
        .resolve_process_bif_index(&Atom::known("erlang"), &Atom::known("process_info"), 2)
        .expect("selected process-BIF resolver owns process_info/2");
    let module = lower_fixture(&bifs);
    for (name, arity, tail) in [("probe", 3, false), ("probe_tail", 2, true)] {
        let body = function_body(&module, name, arity);
        let sites = body
            .iter()
            .filter_map(|instruction| match instruction {
                Instruction::CallExt { arity: 2, dest } if !tail => Some(dest),
                Instruction::CallExtOnly { arity: 2, dest } if tail => Some(dest),
                _ => None,
            })
            .filter(|dest| {
                module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erlang")
                    && module
                        .atom(dest.function)
                        .is_some_and(|atom| atom.as_str() == "process_info")
            })
            .collect::<Vec<_>>();
        assert_eq!(sites.len(), 1, "{name}/{arity} has one process_info/2 site");
        let site = sites[0];
        assert!(site.bif_ref().is_none());
        assert_eq!(site.process_bif_index(), Some(process_info));
        assert!(
            body.iter().all(|instruction| !matches!(
                instruction,
                Instruction::Bif1 { .. }
                    | Instruction::Bif2 { .. }
                    | Instruction::Bif3 { .. }
                    | Instruction::GcBif1 { .. }
                    | Instruction::GcBif2 { .. }
                    | Instruction::GcBif3 { .. }
            )),
            "OTP lowers the trapping process BIF through an external call, never an inline BIF opcode",
        );
    }

    let request_system_task = bifs
        .resolve_process_bif_index(
            &Atom::known("erts_internal"),
            &Atom::known("request_system_task"),
            3,
        )
        .expect("selected process-BIF resolver owns request_system_task/3");
    let requester = function_body(&module, "gc_requester", 1);
    assert_eq!(
        requester
            .iter()
            .filter(|instruction| {
                let Instruction::CallExt { arity: 3, dest } = instruction else {
                    return false;
                };
                module
                    .atom(dest.module)
                    .is_some_and(|atom| atom.as_str() == "erts_internal")
                    && module
                        .atom(dest.function)
                        .is_some_and(|atom| atom.as_str() == "request_system_task")
                    && dest.bif_ref().is_none()
                    && dest.process_bif_index() == Some(request_system_task)
            })
            .count(),
        1,
        "the GC requester uses one exact selected process-BIF system task",
    );
}

fn run_pinned_otp_direct_continuations() -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}} = code:load_abs(\"{}\"), \
         Target = spawn(fun() -> receive stop -> ok end end), \
         NonTail = {FIXTURE}:probe(self(),Target,message_queue_len), \
         receive NonTail -> ok end, \
         Tail = {FIXTURE}:probe_tail(Target,message_queue_len), \
         Target ! stop, \
         io:format(\"~0p~n\",[{{element(4,NonTail),Tail}}]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP direct process-BIF continuation oracle");
    assert!(
        output.status.success(),
        "OTP direct process-BIF continuation oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[cfg(unix)]
fn run_pinned_otp_port_relationship_oracle() -> Option<()> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    otp.require_canonical_beam().ok()?;
    let erl = otp.executable("erl").ok()?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let scratch = std::env::var_os("TMPDIR")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir() && !path.starts_with("/tmp"))
        .expect("Cargo must provide an on-disk, non-tmpfs TMPDIR");
    let eval = format!(
        r#"
        {{module,process_info_selected_transport}} = code:load_abs("{}"),
        Target = spawn(process_info_selected_transport, port_relationship_target, [self()]),
        {{Port, Peer}} = receive
            {{port_relationship_ready, Target, ReadyPort, ReadyPeer}} ->
                {{ReadyPort, ReadyPeer}}
        after 5000 -> erlang:error(port_relationship_ready_timeout)
        end,
        WaitWaiting = fun Poll(0) -> erlang:error(port_relationship_wait_timeout);
                          Poll(Attempts) ->
                              case erlang:process_info(Target, status) of
                                  {{status, waiting}} -> ok;
                                  _ -> receive after 1 -> Poll(Attempts - 1) end
                              end
                      end,
        WaitWaiting(5000),
        true = erlang:is_port(Port),
        true = erlang:is_pid(Peer),
        Initial = erlang:process_info(Target, [status, links, monitors, links, monitors]),
        [{{status, waiting}}, {{links, Links}}, {{monitors, Monitors}},
         {{links, LinksAgain}}, {{monitors, MonitorsAgain}}] = Initial,
        [status, links, monitors, links, monitors] = [Key || {{Key, _}} <- Initial],
        [Port] = Links,
        Links = LinksAgain,
        Monitors = MonitorsAgain,
        2 = length(Monitors),
        true = lists:member({{port, Port}}, Monitors),
        true = lists:member({{process, Peer}}, Monitors),
        Target ! {{port_relationship_close, self()}},
        receive
            {{port_relationship_closed, Target, Port}} -> ok
        after 5000 -> erlang:error(port_relationship_close_timeout)
        end,
        WaitWaiting(5000),
        [{{status, waiting}}, {{links, []}}, {{monitors, AfterClose}},
         {{links, []}}, {{monitors, AfterClose}}] =
            erlang:process_info(Target, [status, links, monitors, links, monitors]),
        [{{process, Peer}}] = AfterClose,
        Target ! {{port_relationship_stop, self()}},
        receive
            {{port_relationship_stopped, Target, Peer}} -> ok
        after 5000 -> erlang:error(port_relationship_stop_timeout)
        end,
        io:format("F303_OTP_PORT_RELATIONSHIPS_PASS~n"),
        halt(0).
        "#,
        fixture.display(),
    );
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(erl)
        .args([
            "-noinput",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "+S",
            "1:1",
            "-eval",
        ])
        .arg(eval)
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", otp.root().join("bin").display()),
        )
        .env("HOME", &scratch)
        .env("TMPDIR", &scratch)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("ERL_CRASH_DUMP", "/dev/null")
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .current_dir(&scratch)
        .output()
        .expect("run pinned OTP Port process-info oracle");
    assert!(
        output.status.success(),
        "pinned OTP Port process-info oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        output.stdout, b"F303_OTP_PORT_RELATIONSHIPS_PASS\n",
        "OTP oracle must validate ordered duplicate keys and Port-monitor retirement"
    );
    Some(())
}

struct Scenario {
    schedulers: Vec<Scheduler>,
    placement: Placement,
    module: Arc<ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        Self::build(false)
    }

    fn new_with_port_bifs() -> Self {
        Self::build(true)
    }

    fn build(activate_port_bifs: bool) -> Self {
        let atoms = AtomTable::default();
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut primary = Scheduler::new(atoms, bifs).expect("qualified test VM clock");
        if activate_port_bifs {
            activate_erlang_wrappers(&mut primary);
        }
        let module = primary
            .activate_portable_module(Arc::new(module))
            .expect("publish the fixture through joined activation");

        let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
        let resolver_placement = Arc::clone(&placement);
        let identity_domain = primary.vm_identity_domain().clone();
        let set = SchedulerSet::build_with_home_of(
            primary,
            2,
            Arc::new(move |pid| {
                *resolver_placement
                    .lock()
                    .expect("placement table poisoned")
                    .get(&local_pid_key(pid, &identity_domain))
                    .unwrap_or(&CALLER_HOME)
            }),
        );
        let schedulers = set.into_schedulers();

        // Runtime residents predate the explicit fixture placement map.
        // Record their real homes so unrelated service traffic cannot be
        // routed through the test's caller-home default.
        {
            let mut homes = placement.lock().expect("placement table poisoned");
            for (home, scheduler) in schedulers.iter().enumerate() {
                for pid in scheduler.test_resident_pids() {
                    homes.insert(local_pid_key(&pid, scheduler.vm_identity_domain()), home);
                }
            }
        }

        Self {
            schedulers,
            placement,
            module,
        }
    }

    fn spawn_fixture(&mut self, home: usize, function: &str, args: Vec<EtfTerm>) -> DreamPid {
        self.spawn_fixture_with_opts(home, function, args, SpawnOpts::default())
    }

    fn spawn_fixture_with_opts(
        &mut self,
        home: usize,
        function: &str,
        args: Vec<EtfTerm>,
        opts: SpawnOpts,
    ) -> DreamPid {
        let function = self.schedulers[home]
            .atom_table()
            .intern(function)
            .expect("intern fixture function");
        let entry = self.schedulers[home]
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare selected process-info fixture arguments");
        let pid =
            self.schedulers[home].spawn_activated_module(Arc::clone(&self.module), entry, opts);
        self.placement
            .lock()
            .expect("placement table poisoned")
            .insert(
                local_pid_key(&pid, self.schedulers[home].vm_identity_domain()),
                home,
            );
        pid
    }

    fn spawn_observer(&mut self) -> DreamPid {
        let observer = self.spawn_fixture(CALLER_HOME, "await_one", vec![]);
        self.drive_until_status(CALLER_HOME, &observer, ProcessStatus::Waiting);
        observer
    }

    fn spawn_target(&mut self) -> DreamPid {
        let ready_observer = self.spawn_observer();
        let target = self.spawn_fixture(
            TARGET_HOME,
            "target",
            vec![EtfTerm::Pid(ready_observer.to_erly())],
        );
        self.drive_until_status(TARGET_HOME, &target, ProcessStatus::Waiting);
        let exits = self.drive_until_exits(std::slice::from_ref(&ready_observer));
        let ready = exits.value(&ready_observer);
        assert_eq!(
            ready,
            &Value::tuple(vec![
                Value::atom("target_ready"),
                Value::Pid(target.clone()),
            ])
        );
        target
    }

    fn spawn_hibernated_target(&mut self) -> DreamPid {
        let ready_observer = self.spawn_observer();
        let target = self.spawn_fixture(
            TARGET_HOME,
            "hibernated_target",
            vec![EtfTerm::Pid(ready_observer.to_erly())],
        );
        // The selected hibernate collection parks in canonical Waiting. The
        // process-info assertions below distinguish its retained hibernate
        // continuation from an ordinary receive and prove no resume code ran.
        self.drive_until_status(TARGET_HOME, &target, ProcessStatus::Waiting);
        let exits = self.drive_until_exits(std::slice::from_ref(&ready_observer));
        assert_eq!(
            exits.value(&ready_observer),
            &Value::tuple(vec![
                Value::atom("hibernated_ready"),
                Value::Pid(target.clone()),
            ])
        );
        target
    }

    fn spawn_sensitive_target(&mut self) -> DreamPid {
        let ready_observer = self.spawn_observer();
        let target = self.spawn_fixture(
            TARGET_HOME,
            "sensitive_target",
            vec![EtfTerm::Pid(ready_observer.to_erly())],
        );
        self.drive_until_status(TARGET_HOME, &target, ProcessStatus::Waiting);
        let exits = self.drive_until_exits(std::slice::from_ref(&ready_observer));
        assert_eq!(
            exits.value(&ready_observer),
            &Value::tuple(vec![
                Value::atom("sensitive_ready"),
                Value::Pid(target.clone()),
            ])
        );
        target
    }

    fn drive_until_query_waiting(&mut self, requester: &DreamPid) {
        for _ in 0..DRIVE_BUDGET {
            #[cfg(feature = "test-observability")]
            let parked = self.schedulers[CALLER_HOME]
                .test_at_process_info_receive_boundary(requester)
                || self.schedulers[CALLER_HOME]
                    .test_at_process_info_owner_query_boundary(requester);
            #[cfg(not(feature = "test-observability"))]
            let parked = self.schedulers[CALLER_HOME].test_with_resident(requester, |process| {
                matches!(
                    process.status,
                    ProcessStatus::Waiting | ProcessStatus::TrapWaiting
                ) && process.pending_trap.is_none()
                    && !process.has_staged_arrival()
                    && process.pending_signal_len() == 0
                    && !process.inbox.has_unscanned_message()
            }) == Some(true);
            if parked {
                #[cfg(feature = "test-observability")]
                assert!(
                    !self.schedulers[CALLER_HOME]
                        .test_has_parked_direct_process_bif_trap(requester)
                );
                return;
            }
            // Waiting is published before required marker ingress is serviced.
            // Drive only the caller so no target reply can satisfy the helper.
            match self.schedulers[CALLER_HOME].run_one() {
                RunResult::Exception(pid, error) if &pid == requester => {
                    panic!("query caller raised before its helper parked: {error:?}")
                }
                RunResult::Exited(pid, reason, _) if &pid == requester => {
                    panic!("query caller exited before its helper parked: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated before the query helper parked")
                }
                _ => {}
            }
        }
        panic!("query caller did not finish helper ingress within the drive budget");
    }

    fn drive_until_status(&mut self, home: usize, pid: &DreamPid, want: ProcessStatus) {
        for _ in 0..DRIVE_BUDGET {
            if self.schedulers[home]
                .test_with_resident(pid, |process| process.status.clone())
                .is_some_and(|status| status == want)
            {
                return;
            }
            match self.schedulers[home].run_one() {
                RunResult::Exception(exited, error) if &exited == pid => {
                    panic!("fixture process {pid:?} raised before {want:?}: {error:?}")
                }
                RunResult::Exited(exited, reason, _) if &exited == pid => {
                    panic!("fixture process {pid:?} exited before {want:?}: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while waiting for fixture status")
                }
                _ => {}
            }
        }
        panic!("fixture process {pid:?} did not reach {want:?}");
    }

    fn drive_until_absent(&mut self, home: usize, pid: &DreamPid) {
        for _ in 0..DRIVE_BUDGET {
            if !self.schedulers[home].test_contains_resident(pid) {
                return;
            }
            match self.schedulers[home].run_one() {
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while retiring fixture process")
                }
                _ => {}
            }
        }
        panic!("fixture process {pid:?} did not retire");
    }

    fn drive_until_exits(&mut self, awaited: &[DreamPid]) -> ExitSet {
        let mut exits = ExitSet::default();
        for _ in 0..DRIVE_BUDGET {
            for scheduler in &mut self.schedulers {
                match scheduler.run_one() {
                    RunResult::Exited(pid, reason, value)
                        if awaited.iter().any(|awaited| awaited == &pid) =>
                    {
                        assert!(
                            matches!(&reason, SchedulerExitReason::Normal),
                            "awaited fixture process {pid:?} exited abnormally: {reason:?}"
                        );
                        exits.insert(pid, decode_owned(value));
                    }
                    RunResult::Exception(
                        pid,
                        dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
                    ) if awaited.iter().any(|awaited| awaited == &pid) => {
                        let (class, flags, reason, stacktrace) = exception.into_parts();
                        panic!(
                            "awaited fixture process {pid:?} raised {class:?}/{flags:?}: reason={:?} stacktrace={:?}",
                            decode_owned(reason),
                            decode_owned(stacktrace),
                        )
                    }
                    RunResult::Exception(pid, error)
                        if awaited.iter().any(|awaited| awaited == &pid) =>
                    {
                        panic!("awaited fixture process {pid:?} raised: {error:?}")
                    }
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("node terminated while driving fixture processes")
                    }
                    _ => {}
                }
            }
            if awaited.iter().all(|pid| exits.contains(pid)) {
                return exits;
            }
        }
        let missing: Vec<_> = awaited.iter().filter(|pid| !exits.contains(pid)).collect();
        panic!("fixture processes did not exit within the drive budget: {missing:?}");
    }

    fn drive_home_until_exits(&mut self, home: usize, awaited: &[DreamPid]) -> ExitSet {
        let mut exits = ExitSet::default();
        for _ in 0..DRIVE_BUDGET {
            match self.schedulers[home].run_one() {
                RunResult::Exited(pid, reason, value)
                    if awaited.iter().any(|awaited| awaited == &pid) =>
                {
                    assert!(
                        matches!(&reason, SchedulerExitReason::Normal),
                        "awaited fixture process {pid:?} exited abnormally: {reason:?}"
                    );
                    exits.insert(pid, decode_owned(value));
                }
                RunResult::Exception(
                    pid,
                    dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
                ) if awaited.iter().any(|awaited| awaited == &pid) => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "awaited fixture process {pid:?} raised {class:?}/{flags:?}: reason={:?} stacktrace={:?}",
                        decode_owned(reason),
                        decode_owned(stacktrace),
                    )
                }
                RunResult::Exception(pid, error)
                    if awaited.iter().any(|awaited| awaited == &pid) =>
                {
                    panic!("awaited fixture process {pid:?} raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving one fixture home")
                }
                _ => {}
            }
            if awaited.iter().all(|pid| exits.contains(pid)) {
                return exits;
            }
        }
        let missing: Vec<_> = awaited.iter().filter(|pid| !exits.contains(pid)).collect();
        panic!(
            "fixture processes did not exit on home {home} within the drive budget: {missing:?}"
        );
    }

    #[cfg(feature = "test-observability")]
    fn drive_home_until_exception(
        &mut self,
        home: usize,
        awaited: &DreamPid,
    ) -> dreamvm_sched::SchedulerRunError {
        for _ in 0..DRIVE_BUDGET {
            match self.schedulers[home].run_one() {
                RunResult::Exception(pid, error) if &pid == awaited => return error,
                RunResult::Exited(pid, reason, _) if &pid == awaited => {
                    panic!("fixture process {pid:?} exited instead of raising: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving one fixture exception")
                }
                _ => {}
            }
        }
        panic!("fixture process {awaited:?} did not raise within the drive budget");
    }

    #[cfg(feature = "test-observability")]
    fn drain_target_request(&mut self, target: &DreamPid) {
        for _ in 0..DRIVE_BUDGET {
            match self.schedulers[TARGET_HOME].run_one() {
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("process-info target raised while retiring its request: {error:?}")
                }
                RunResult::Exited(pid, reason, _) if &pid == target => {
                    panic!("process-info target exited while retiring its request: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while retiring the process-info request")
                }
                _ => {}
            }
            if self.schedulers[TARGET_HOME]
                .test_with_resident(target, |process| {
                    process.status == ProcessStatus::Waiting && process.pending_signal_len() == 0
                })
                .unwrap_or(false)
            {
                return;
            }
        }
        panic!("process-info target did not retire its accepted request");
    }

    fn settle(&mut self, rounds: usize) {
        for _ in 0..rounds {
            for scheduler in &mut self.schedulers {
                match scheduler.run_one() {
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("node terminated while settling fixture traffic")
                    }
                    _ => {}
                }
            }
        }
    }
}

#[derive(Default)]
struct ExitSet(Vec<(DreamPid, Value)>);

impl ExitSet {
    fn insert(&mut self, pid: DreamPid, value: Value) {
        if !self.contains(&pid) {
            self.0.push((pid, value));
        }
    }

    fn contains(&self, pid: &DreamPid) -> bool {
        self.0.iter().any(|(exited, _)| exited == pid)
    }

    fn value(&self, pid: &DreamPid) -> &Value {
        &self
            .0
            .iter()
            .find(|(exited, _)| exited == pid)
            .unwrap_or_else(|| panic!("missing exit value for {pid:?}"))
            .1
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Small(i64),
    Atom(String),
    Nil,
    Pid(DreamPid),
    Port(DreamPort),
    Tuple(Vec<Self>),
    Cons(Box<Self>, Box<Self>),
    Map(Vec<(Self, Self)>),
}

impl Value {
    fn atom(name: &str) -> Self {
        Self::Atom(name.to_owned())
    }

    fn tuple(fields: Vec<Self>) -> Self {
        Self::Tuple(fields)
    }

    #[cfg(feature = "test-observability")]
    fn list(values: Vec<Self>) -> Self {
        values.into_iter().rev().fold(Self::Nil, |tail, head| {
            Self::Cons(Box::new(head), Box::new(tail))
        })
    }
}

enum Token {
    Value(Value),
    BeginTuple(usize),
    BeginCons,
    BeginMap(usize),
    End,
}

#[derive(Default)]
struct TokenVisitor(Vec<Token>);

impl OwnedTermVisitor for TokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        let token = match event {
            OwnedTermVisitEvent::Small(value) => Token::Value(Value::Small(value)),
            OwnedTermVisitEvent::Atom(value) => {
                Token::Value(Value::Atom(value.as_str().to_owned()))
            }
            OwnedTermVisitEvent::Nil => Token::Value(Value::Nil),
            OwnedTermVisitEvent::Pid(value) => Token::Value(Value::Pid(value)),
            OwnedTermVisitEvent::Port(value) => Token::Value(Value::Port(value)),
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::BeginCons => Token::BeginCons,
            OwnedTermVisitEvent::BeginMap { pair_count } => Token::BeginMap(pair_count),
            OwnedTermVisitEvent::End => Token::End,
            OwnedTermVisitEvent::Float(_)
            | OwnedTermVisitEvent::BigInt { .. }
            | OwnedTermVisitEvent::Reference(_)
            | OwnedTermVisitEvent::Binary { .. }
            | OwnedTermVisitEvent::BeginFun(_)
            | OwnedTermVisitEvent::BeginNativeRecord(_) => {
                return Err("unexpected value family in process-info transport result");
            }
        };
        self.0.push(token);
        Ok(())
    }
}

fn decode_owned(value: OwnedTerm) -> Value {
    let mut visitor = TokenVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "owned process result could not be projected"
    );
    let mut tokens = visitor.0.into_iter();
    let value = decode_token(&mut tokens);
    assert!(tokens.next().is_none(), "owned result had trailing events");
    value
}

fn decode_token(tokens: &mut impl Iterator<Item = Token>) -> Value {
    match tokens.next().expect("owned result ended before its root") {
        Token::Value(value) => value,
        Token::BeginTuple(arity) => {
            let fields = (0..arity).map(|_| decode_token(tokens)).collect();
            assert!(matches!(tokens.next(), Some(Token::End)));
            Value::Tuple(fields)
        }
        Token::BeginCons => {
            let head = decode_token(tokens);
            let tail = decode_token(tokens);
            assert!(matches!(tokens.next(), Some(Token::End)));
            Value::Cons(Box::new(head), Box::new(tail))
        }
        Token::BeginMap(pair_count) => {
            let pairs = (0..pair_count)
                .map(|_| (decode_token(tokens), decode_token(tokens)))
                .collect();
            assert!(matches!(tokens.next(), Some(Token::End)));
            Value::Map(pairs)
        }
        Token::End => panic!("owned result began with a container end"),
    }
}

fn proper_list(value: &Value) -> Vec<&Value> {
    let mut values = Vec::new();
    let mut cursor = value;
    loop {
        match cursor {
            Value::Nil => return values,
            Value::Cons(head, tail) => {
                values.push(head.as_ref());
                cursor = tail.as_ref();
            }
            other => panic!("expected a proper list, found {other:?}"),
        }
    }
}

fn map_value<'a>(value: &'a Value, key: &str) -> &'a Value {
    let Value::Map(pairs) = value else {
        panic!("expected a map, found {value:?}");
    };
    pairs
        .iter()
        .find_map(|(candidate, value)| (candidate == &Value::atom(key)).then_some(value))
        .unwrap_or_else(|| panic!("map is missing key {key}: {pairs:?}"))
}

fn assert_waiting_snapshot(value: &Value) {
    let fields = proper_list(value);
    assert_eq!(fields.len(), 3, "exact process-info item count");
    assert_eq!(
        fields[0],
        &Value::tuple(vec![Value::atom("status"), Value::atom("waiting")])
    );
    assert_eq!(
        fields[1],
        &Value::tuple(vec![Value::atom("messages"), Value::Nil])
    );
    assert_eq!(
        fields[2],
        &Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(0),])
    );
}

fn assert_empty_message_queue_snapshot(value: &Value) {
    assert_eq!(
        value,
        &Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(0),])
    );
}

fn envelope_fields<'a>(value: &'a Value, tag: &str, arity: usize) -> &'a [Value] {
    let Value::Tuple(fields) = value else {
        panic!("expected {tag} envelope, found {value:?}");
    };
    assert_eq!(fields.len(), arity, "{tag} envelope arity");
    assert_eq!(fields[0], Value::atom(tag), "{tag} envelope tag");
    fields
}

fn info_items() -> EtfTerm {
    atom_list(&["status", "messages", "message_queue_len"])
}

fn process_info_row_value<'a>(row: &'a Value, key: &str) -> &'a Value {
    let Value::Tuple(fields) = row else {
        panic!("expected process-info {key} pair, found {row:?}");
    };
    assert_eq!(fields.len(), 2, "process-info {key} pair arity");
    assert_eq!(fields[0], Value::atom(key), "process-info row key");
    &fields[1]
}

fn assert_monitor_rows(value: &Value, expected: &[Value]) {
    let rows = proper_list(value);
    assert_eq!(rows.len(), expected.len(), "exact outgoing monitor count");
    for expected in expected {
        assert!(
            rows.contains(&expected),
            "missing monitor row {expected:?} in {rows:?}"
        );
    }
}

fn assert_port_relationship_snapshot(
    result: &Value,
    requester: &DreamPid,
    target: &DreamPid,
    port: &DreamPort,
    peer: &DreamPid,
    after_close: bool,
) {
    let reply = envelope_fields(result, "process_info_reply", 4);
    assert_eq!(reply[1], Value::Pid(requester.clone()));
    assert_eq!(reply[2], Value::Pid(target.clone()));

    let rows = proper_list(&reply[3]);
    assert_eq!(rows.len(), 5, "all requested rows, including duplicates");
    let keys = ["status", "links", "monitors", "links", "monitors"];
    for (row, key) in rows.iter().zip(keys) {
        let _ = process_info_row_value(row, key);
    }
    assert_eq!(
        process_info_row_value(rows[0], "status"),
        &Value::atom("waiting"),
        "the target is parked in its receive between observations"
    );

    let links = process_info_row_value(rows[1], "links");
    let monitor_rows = process_info_row_value(rows[2], "monitors");
    if after_close {
        assert_eq!(links, &Value::Nil, "closing the Port removes the link");
        assert_monitor_rows(
            monitor_rows,
            &[Value::tuple(vec![
                Value::atom("process"),
                Value::Pid(peer.clone()),
            ])],
        );
    } else {
        let links = proper_list(links);
        assert_eq!(links.len(), 1, "only the explicitly linked Port is present");
        assert_eq!(links[0], &Value::Port(port.clone()));
        assert_monitor_rows(
            monitor_rows,
            &[
                Value::tuple(vec![Value::atom("process"), Value::Pid(peer.clone())]),
                Value::tuple(vec![Value::atom("port"), Value::Port(port.clone())]),
            ],
        );
    }
    assert_eq!(rows[1], rows[3], "duplicate links keys retain their values");
    assert_eq!(
        rows[2], rows[4],
        "duplicate monitors keys retain their values"
    );
}

fn run_probe(scenario: &mut Scenario, target: &DreamPid, items: EtfTerm) -> Value {
    let observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            EtfTerm::Pid(observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            items,
        ],
    );
    scenario.drive_until_query_waiting(&requester);
    let exits = scenario.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));
    assert!(
        !scenario.schedulers[CALLER_HOME].test_contains_resident(&requester),
        "one resumed non-tail continuation exits once and retains no parked holder",
    );
    exits.value(&requester).clone()
}

#[test]
fn foreign_process_info_non_tail_and_tail_continuations_resume_once() {
    let Some(otp) = run_pinned_otp_direct_continuations() else {
        eprintln!("skipping pinned OTP comparison: OTP toolchain unavailable");
        return;
    };
    assert_eq!(
        otp, "{{message_queue_len,0},{message_queue_len,0}}\n",
        "pinned OTP defines both direct continuation results",
    );
    assert_direct_process_info_call_sites();

    let mut ordinary = Scenario::new();
    let target = ordinary.spawn_target();
    let reply = run_probe(&mut ordinary, &target, atom("message_queue_len"));
    let reply = envelope_fields(&reply, "process_info_reply", 4);
    assert_eq!(reply[2], Value::Pid(target));
    assert_empty_message_queue_snapshot(&reply[3]);

    let mut tail = Scenario::new();
    let target = tail.spawn_target();
    let requester = tail.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![EtfTerm::Pid(target.to_erly()), atom("message_queue_len")],
    );
    tail.drive_until_query_waiting(&requester);
    let exits = tail.drive_until_exits(std::slice::from_ref(&requester));
    assert_empty_message_queue_snapshot(exits.value(&requester));
    assert!(
        !tail.schedulers[CALLER_HOME].test_contains_resident(&requester),
        "one resumed tail continuation exits once and retains no parked holder",
    );
}

#[test]
#[cfg(unix)]
fn selected_process_info_includes_real_port_links_and_monitors_until_close() {
    if run_pinned_otp_port_relationship_oracle().is_none() {
        eprintln!("skipping pinned OTP Port comparison: OTP toolchain unavailable");
        return;
    }

    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime for real Port I/O");
    let _runtime_guard = runtime.enter();
    let mut scenario = Scenario::new_with_port_bifs();

    let ready_observer = scenario.spawn_observer();
    let target = scenario.spawn_fixture(
        TARGET_HOME,
        "port_relationship_target",
        vec![EtfTerm::Pid(ready_observer.to_erly())],
    );
    let exits = scenario.drive_until_exits(std::slice::from_ref(&ready_observer));
    let ready = envelope_fields(exits.value(&ready_observer), "port_relationship_ready", 4);
    assert_eq!(ready[1], Value::Pid(target.clone()));
    let port = match &ready[2] {
        Value::Port(port) => port.clone(),
        other => panic!("the fixture must return its live Port identity, got {other:?}"),
    };
    let peer = match &ready[3] {
        Value::Pid(peer) => peer.clone(),
        other => panic!("the fixture must return its live monitor target, got {other:?}"),
    };
    scenario.drive_until_status(TARGET_HOME, &target, ProcessStatus::Waiting);

    let items = atom_list(&["status", "links", "monitors", "links", "monitors"]);
    let initial = run_probe(&mut scenario, &target, items.clone());
    let requester = match &envelope_fields(&initial, "process_info_reply", 4)[1] {
        Value::Pid(requester) => requester.clone(),
        other => panic!("process-info reply must identify its requester, got {other:?}"),
    };
    assert_port_relationship_snapshot(&initial, &requester, &target, &port, &peer, false);

    let close_observer = scenario.spawn_observer();
    let closer = scenario.spawn_fixture(
        CALLER_HOME,
        "port_relationship_close",
        vec![
            EtfTerm::Pid(close_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
        ],
    );
    let exits = scenario.drive_until_exits(&[closer.clone(), close_observer.clone()]);
    assert_eq!(exits.value(&closer), &Value::atom("ok"));
    let closed = envelope_fields(exits.value(&close_observer), "port_relationship_closed", 3);
    assert_eq!(closed[1], Value::Pid(target.clone()));
    assert_eq!(closed[2], Value::Port(port.clone()));
    scenario.drive_until_status(TARGET_HOME, &target, ProcessStatus::Waiting);

    let after_close = run_probe(&mut scenario, &target, items);
    let requester = match &envelope_fields(&after_close, "process_info_reply", 4)[1] {
        Value::Pid(requester) => requester.clone(),
        other => panic!("process-info reply must identify its requester, got {other:?}"),
    };
    assert_port_relationship_snapshot(&after_close, &requester, &target, &port, &peer, true);

    let stop_observer = scenario.spawn_observer();
    let stopper = scenario.spawn_fixture(
        CALLER_HOME,
        "port_relationship_stop",
        vec![
            EtfTerm::Pid(stop_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
        ],
    );
    let exits =
        scenario.drive_until_exits(&[target.clone(), stopper.clone(), stop_observer.clone()]);
    assert_eq!(exits.value(&target), &Value::atom("ok"));
    assert_eq!(exits.value(&stopper), &Value::atom("ok"));
    let stopped = envelope_fields(exits.value(&stop_observer), "port_relationship_stopped", 3);
    assert_eq!(stopped[1], Value::Pid(target));
    assert_eq!(stopped[2], Value::Pid(peer));
}

#[cfg(feature = "test-observability")]
#[test]
fn foreign_process_info_helper_survives_requested_major_gc_while_parked() {
    assert_direct_process_info_call_sites();

    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            EtfTerm::Pid(observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            atom_list(&["message_queue_len", "messages"]),
        ],
    );
    scenario.drive_until_query_waiting(&requester);

    let collections_before = scenario.schedulers[CALLER_HOME]
        .vm_registries()
        .gc_accounting
        .totals()
        .0;
    let collector = scenario.spawn_fixture_with_opts(
        CALLER_HOME,
        "gc_requester",
        vec![EtfTerm::Pid(requester.to_erly())],
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            min_heap_size: Some(100_000),
            ..SpawnOpts::default()
        },
    );
    let collected = scenario.drive_home_until_exits(CALLER_HOME, std::slice::from_ref(&collector));
    assert_eq!(collected.value(&collector), &Value::atom("ok"));
    assert_eq!(
        scenario.schedulers[CALLER_HOME]
            .vm_registries()
            .gc_accounting
            .totals()
            .0,
        collections_before + 1,
        "the real system task collects the parked caller exactly once",
    );
    assert_eq!(
        scenario.schedulers[CALLER_HOME]
            .test_with_resident(&requester, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
        "the withheld process-info target cannot complete the parked call",
    );

    scenario.drive_until_query_waiting(&requester);

    let exits = scenario.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));
    let reply = envelope_fields(exits.value(&requester), "process_info_reply", 4);
    assert_eq!(reply[2], Value::Pid(target));
    let rows = proper_list(&reply[3]);
    assert_eq!(rows.len(), 2);
    assert_empty_message_queue_snapshot(rows[0]);
    assert_eq!(*process_info_row_value(rows[1], "messages"), Value::Nil);
    assert!(!scenario.schedulers[CALLER_HOME].test_contains_resident(&requester));
}

#[cfg(feature = "test-observability")]
#[test]
fn direct_process_bif_trap_seat_returns_every_refused_future_intact() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), fixture_bif_table()).expect("qualified test VM clock");
    let resident = scheduler.test_admit_resident(SpawnOpts::default());

    let installed: TrapFuture = Box::pin(std::future::pending());
    assert!(
        scheduler
            .test_install_pending_direct_process_bif_trap(&resident, installed)
            .is_ok()
    );
    assert_eq!(
        scheduler.test_with_resident(&resident, |process| {
            (process.status.clone(), process.pending_trap.is_some())
        }),
        Some((ProcessStatus::TrapWaiting, true)),
        "the successful lower seat publishes the exact future and trap status",
    );

    let occupied_drop = Arc::new(AtomicBool::new(false));
    let occupied = scheduler
        .test_install_pending_direct_process_bif_trap(
            &resident,
            hostile_pending_trap(Arc::clone(&occupied_drop)),
        )
        .expect_err("an occupied trap seat must return the candidate future");
    assert!(!occupied_drop.load(Ordering::SeqCst));
    assert_eq!(
        scheduler.test_take_pending_trap_pids(),
        vec![resident.clone()]
    );
    assert!(
        scheduler.test_take_pending_trap_pids().is_empty(),
        "an occupied refusal cannot duplicate the sole pending-trap index",
    );
    let occupied_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(occupied)));
    assert!(occupied_panic.is_err());
    assert!(occupied_drop.load(Ordering::SeqCst));

    let mut foreign_scheduler =
        Scheduler::new(AtomTable::default(), fixture_bif_table()).expect("qualified test VM clock");
    let absent = foreign_scheduler.test_admit_resident(SpawnOpts::default());
    let absent_drop = Arc::new(AtomicBool::new(false));
    let absent_future = scheduler
        .test_install_pending_direct_process_bif_trap(
            &absent,
            hostile_pending_trap(Arc::clone(&absent_drop)),
        )
        .expect_err("an absent resident must return the candidate future");
    assert!(!absent_drop.load(Ordering::SeqCst));
    let absent_panic =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(absent_future)));
    assert!(absent_panic.is_err());
    assert!(absent_drop.load(Ordering::SeqCst));
}

#[cfg(feature = "test-observability")]
fn assert_parked_direct_process_bif_terminal(completion: TrapCompletion, expected_reason: &str) {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "display_tail",
        vec![EtfTerm::Pid(target.to_erly())],
    );
    scenario.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);
    assert!(scenario.schedulers[CALLER_HOME].test_has_parked_direct_process_bif_trap(&requester));
    assert_eq!(
        scenario.schedulers[CALLER_HOME]
            .test_with_resident(&requester, |process| process.pending_trap.is_some()),
        Some(true),
    );

    let parked = scenario.schedulers[CALLER_HOME]
        .test_with_resident_mut_preserving_membership(&requester, |process| {
            process
                .pending_trap
                .replace(Box::pin(std::future::ready(completion)))
        })
        .flatten()
        .expect("the real ProcessBIF trap retains its original pending future");
    drop(parked);
    let error = scenario.drive_home_until_exception(CALLER_HOME, &requester);
    let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = error else {
        panic!("direct ProcessBIF completion installed the wrong failure: {error:?}");
    };
    let (class, _flags, reason, _stacktrace) = exception.into_parts();
    assert_eq!(class, Class::Error);
    assert_eq!(decode_owned(reason), Value::atom(expected_reason));
    assert!(!scenario.schedulers[CALLER_HOME].test_contains_resident(&requester));

    scenario.drain_target_request(&target);
    for _ in 0..8 {
        match scenario.schedulers[CALLER_HOME].run_one() {
            RunResult::Exited(pid, _, _) | RunResult::Exception(pid, _) if pid == requester => {
                panic!("one consumed direct ProcessBIF holder published a duplicate terminal")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while checking the consumed direct ProcessBIF holder")
            }
            _ => {}
        }
    }
}

#[cfg(feature = "test-observability")]
#[test]
fn direct_process_bif_holder_correlates_raised_failed_and_unattempted_latches() {
    assert_parked_direct_process_bif_terminal(
        TrapCompletion::Resume(dreamvm_error::resume::raise_build(
            Class::Error,
            |builder| {
                let reason = builder.atom(Atom::known("injected_process_bif_raise"))?;
                builder.select_result(reason)
            },
        )),
        "injected_process_bif_raise",
    );
    assert_parked_direct_process_bif_terminal(
        TrapCompletion::Resume(dreamvm_error::resume::return_build(|_builder| {
            Err(RegionSetTermBuildRejection::Allocation)
        })),
        "system_limit",
    );
    assert_parked_direct_process_bif_terminal(
        TrapCompletion::Resume(Box::new(UnattemptedTrapRecipe)),
        "system_limit",
    );

    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "display_tail",
        vec![EtfTerm::Pid(target.to_erly())],
    );
    scenario.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);
    assert!(scenario.schedulers[CALLER_HOME].test_has_parked_direct_process_bif_trap(&requester));
    let parked = scenario.schedulers[CALLER_HOME]
        .test_with_resident_mut_preserving_membership(&requester, |process| {
            process
                .pending_trap
                .replace(Box::pin(std::future::ready(TrapCompletion::Resume(
                    Box::new(CommitThenPanicTrapRecipe),
                ))))
        })
        .flatten()
        .expect("the real ProcessBIF trap retains its original pending future");
    drop(parked);
    let exits = scenario.drive_home_until_exits(CALLER_HOME, std::slice::from_ref(&requester));
    assert_eq!(
        exits.value(&requester),
        &Value::atom("committed_before_panic")
    );
    assert!(!scenario.schedulers[CALLER_HOME].test_has_parked_direct_process_bif_trap(&requester));
    scenario.drain_target_request(&target);
}

#[cfg(feature = "test-observability")]
#[test]
fn trapped_abnormal_exit_preserves_foreign_query_receive() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_trapped_exit",
        vec![
            EtfTerm::Pid(target.to_erly()),
            atom_list(&["message_queue_len", "messages"]),
        ],
    );
    scenario.drive_until_query_waiting(&requester);
    scenario.schedulers[CALLER_HOME]
        .test_with_resident_mut_preserving_membership(&requester, |process| {
            process.flags.trap_exit = true;
        })
        .expect("the parked requester remains on its exact owner");

    assert!(
        scenario.schedulers[CALLER_HOME].test_with_resident_ops(|residents| {
            residents.enqueue_exit_signal(
                &requester,
                target.clone(),
                dreamvm_process::ExitReason::SystemLimit,
                false,
                false,
            )
        })
    );
    scenario.schedulers[CALLER_HOME].wake_for_signal(requester.clone());
    // OTP erl_proc_sig_queue.c converts a trapped exit to an ordinary
    // {'EXIT', From, Reason} message. await_result/1 selects only its Ref.
    scenario.drive_until_query_waiting(&requester);
    let exits = scenario.drive_until_exits(std::slice::from_ref(&requester));
    assert_eq!(
        exits.value(&requester),
        &Value::tuple(vec![
            Value::list(vec![
                Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(0)]),
                Value::tuple(vec![Value::atom("messages"), Value::Nil]),
            ]),
            Value::tuple(vec![
                Value::atom("EXIT"),
                Value::Pid(target.clone()),
                Value::atom("system_limit")
            ]),
        ]),
        "the real reply resumes once and leaves the trapped exit for the caller receive",
    );
    assert!(!scenario.schedulers[CALLER_HOME].test_has_parked_direct_process_bif_trap(&requester));
    assert!(!scenario.schedulers[CALLER_HOME].test_contains_resident(&requester));
    scenario.drain_target_request(&target);
}

#[cfg(feature = "test-observability")]
#[test]
fn fatal_exit_retires_foreign_query_receive() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![
            EtfTerm::Pid(target.to_erly()),
            atom_list(&["message_queue_len", "messages"]),
        ],
    );
    scenario.drive_until_query_waiting(&requester);

    // Selected `exit/2` is outside this cut. Inject the same production
    // direct-kill signal shape that its owner-side implementation publishes,
    // then apply the normal signal wake gate.
    assert!(
        scenario.schedulers[CALLER_HOME].test_with_resident_ops(|residents| {
            residents.enqueue_exit_signal(
                &requester,
                target.clone(),
                dreamvm_process::ExitReason::Kill,
                false,
                false,
            )
        })
    );
    scenario.schedulers[CALLER_HOME].wake_for_signal(requester.clone());
    scenario.drive_until_absent(CALLER_HOME, &requester);
    assert!(!scenario.schedulers[CALLER_HOME].test_has_parked_direct_process_bif_trap(&requester));

    scenario.drain_target_request(&target);
    let conserved = scenario.schedulers[TARGET_HOME]
        .test_with_resident(&target, |process| {
            (
                process.status.clone(),
                process.pending_introspect_is_empty(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::ResidentIntrospectSource),
            )
        })
        .expect("the live target retires the dead requester's source");
    assert_eq!(conserved, (ProcessStatus::Waiting, true, 0));
}

#[test]
fn self_process_info_preserves_selected_receive_candidate() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP installation is available");
    let fixture = dreamvm_test_fixtures::fixture_path("receive_self_probe").with_extension("");
    let eval = format!(
        "{{module,receive_self_probe}} = code:load_abs(\"{}\"), self() ! first, self() ! second, io:format(\"~w~n\", [receive_self_probe:run()]), halt().",
        fixture.display(),
    );
    let output = std::process::Command::new(otp.executable("erl").expect("pinned erl executable"))
        .args(["-noshell", "-eval", &eval])
        .output()
        .expect("run selected-receive self-query oracle");
    assert!(
        output.status.success(),
        "selected-receive oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = dreamvm_test_harness::parse_term_notation(
        String::from_utf8(output.stdout)
            .expect("OTP notation is UTF-8")
            .trim(),
    )
    .expect("parse selected-receive oracle");
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("receive_self_probe")
        .expect("load selected-receive self-query fixture");
    harness
        .load_fixture(FIXTURE)
        .expect("load self-query sender fixture");
    let result = harness.run_scheduled_etf(FIXTURE, "self_query_receive_probe", &[]);
    let actual =
        dreamvm_etf::owned_to_etf(result.expect_ok()).expect("selected-receive result is portable");
    assert_eq!(
        actual, expected,
        "the query preserves the original candidate and unread order"
    );
}

#[test]
fn foreign_process_info_receive_helper_resets_caller_save_pointer() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP installation is available");
    otp.require_canonical_beam()
        .expect("the foreign receive oracle must be C BEAM");
    for (driver, probe, expected) in [
        (
            "receive_foreign_driver",
            "receive_foreign_probe",
            "{{matched,{messages,[target_first,target_second]},{messages,[first,second]},{messages,[second]}},{messages,[second]},{messages,[target_first,target_second]}}",
        ),
        (
            "receive_foreign_skip_driver",
            "receive_foreign_skip_probe",
            "{{matched,{messages,[target_first,target_second]},{messages,[first,second,third]},{messages,[second,third]}},{messages,[second,third]},{messages,[target_first,target_second]}}",
        ),
    ] {
        let expected = dreamvm_test_harness::parse_term_notation(expected)
            .expect("the complete receive result is valid notation");
        let driver_path = dreamvm_test_fixtures::fixture_path(driver).with_extension("");
        let probe_path = dreamvm_test_fixtures::fixture_path(probe).with_extension("");
        let eval = format!(
            "{{module,{probe}}} = code:load_abs(\"{}\"), {{module,{driver}}} = code:load_abs(\"{}\"), io:format(\"~w~n\", [{driver}:run()]), halt().",
            probe_path.display(),
            driver_path.display(),
        );
        let output = Command::new("timeout")
            .args(["--kill-after=5s", "30s"])
            .arg(otp.executable("erl").expect("pinned erl executable"))
            .args([
                "+S", "1:1", "+A", "1", "-noshell", "-noinput", "-eval", &eval,
            ])
            .output()
            .expect("run foreign-query selected-receive oracle");
        assert!(
            output.status.success(),
            "{driver}: OTP leg failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let oracle = dreamvm_test_harness::parse_term_notation(
            String::from_utf8(output.stdout)
                .expect("OTP notation is UTF-8")
                .trim(),
        )
        .expect("parse the complete foreign receive oracle result");
        assert_eq!(oracle, expected, "{driver}: pinned OTP value and order");

        let mut scheduler = Scheduler::new(AtomTable::default(), fixture_bif_table())
            .expect("qualified foreign receive test VM clock");
        for fixture in ["otp/erlang", "otp/lists", "otp/maps", probe, driver] {
            let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
                .unwrap_or_else(|error| panic!("{fixture}: parse receive fixture: {error}"));
            let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                .unwrap_or_else(|error| panic!("{fixture}: lower receive fixture: {error}"));
            scheduler
                .activate_portable_module(Arc::new(module))
                .unwrap_or_else(|error| panic!("{fixture}: activate receive fixture: {error}"));
        }
        let module = scheduler.atom_table().intern(driver).expect("driver atom");
        let owner = scheduler
            .acquire_current_dispatch_module(&module)
            .expect("receive driver is activated");
        let function = scheduler.atom_table().intern("run").expect("entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[])
            .expect("prepare foreign receive driver");
        let pid = scheduler.spawn_activated_module(owner, entry, SpawnOpts::default());
        let value = (0..DRIVE_BUDGET)
            .find_map(|_| match scheduler.run_one() {
                RunResult::Exited(exit, reason, value) if exit == pid => {
                    assert!(
                        matches!(reason, SchedulerExitReason::Normal),
                        "{driver}: DREAM entry exited abnormally: {reason:?}"
                    );
                    Some(value)
                }
                RunResult::Exception(exit, error) if exit == pid => {
                    panic!("{driver}: DREAM entry raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("{driver}: DREAM node terminated before entry returned")
                }
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!(
                    "{driver}: DREAM leg did not return within {DRIVE_BUDGET} scheduler steps; entry status: {:?}",
                    scheduler.test_with_resident(&pid, |process| process.status.clone())
                )
            });
        let actual =
            dreamvm_etf::owned_to_etf(value).expect("the complete receive result is portable");
        // The skip probe selects second, but the real foreign-query helper
        // resets save-first: the outer removal consumes first. The target's
        // own two unread messages are unchanged in both cases.
        assert_eq!(
            actual, expected,
            "{driver}: full caller/target value and order"
        );
    }
}

#[test]
fn direct_self_process_info_contract_matches_pinned_otp() {
    process_info_contract_matches_pinned_otp("self_query_contract");
}

#[test]
fn populated_process_info_receipts_match_pinned_otp() {
    process_info_contract_matches_pinned_otp("populated_query_contract");
}

fn process_info_contract_matches_pinned_otp(function: &str) {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP installation is available");
    otp.require_canonical_beam()
        .expect("the self-query oracle must be C BEAM");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}} = code:load_abs(\"{}\"), io:format(\"~w~n\", [{FIXTURE}:{function}()]), halt().",
        fixture.display(),
    );
    let mut oracle =
        std::process::Command::new(otp.executable("erl").expect("pinned erl executable"));
    if function == "foreign_query_contract" {
        // One physical owner makes the target lock available while the real
        // caller measures its positive-budget direct-query receipt.
        oracle.args(["+S", "1:1"]);
    }
    let output = oracle
        .args(["-noshell", "-eval", &eval])
        .output()
        .expect("run self-query oracle");
    assert!(
        output.status.success(),
        "self-query oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = dreamvm_test_harness::parse_term_notation(
        String::from_utf8(output.stdout)
            .expect("OTP notation is UTF-8")
            .trim(),
    )
    .expect("parse self-query oracle");
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("load self-query fixture");
    let result = harness.run_scheduled_etf(FIXTURE, function, &[]);
    let actual =
        dreamvm_etf::owned_to_etf(result.expect_ok()).expect("self-query result is portable");
    assert_eq!(
        actual, expected,
        "{function} behavior and raw query receipts match OTP"
    );
}

#[test]
fn self_status_is_running_in_singleton_and_list_forms() {
    let mut scenario = Scenario::new();
    let observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "self_status",
        vec![EtfTerm::Pid(observer.to_erly())],
    );
    let exits = scenario.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));

    let reply = envelope_fields(exits.value(&requester), "self_status_reply", 4);
    assert_eq!(reply[1], Value::Pid(requester));
    let running = Value::tuple(vec![Value::atom("status"), Value::atom("running")]);
    assert_eq!(reply[2], running, "singleton self status is running");
    assert_eq!(
        proper_list(&reply[3]),
        vec![&running],
        "list-form self status observes the same running instruction"
    );
}

#[test]
fn request_cutoff_excludes_later_ordinary_suffix_and_reports_waiting() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let reply_observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            EtfTerm::Pid(reply_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            info_items(),
        ],
    );
    scenario.drive_until_query_waiting(&requester);

    let marker_observer = scenario.spawn_observer();
    let marker = atom("after_request_cutoff");
    let marker_sender = scenario.spawn_fixture(
        CALLER_HOME,
        "marker",
        vec![
            EtfTerm::Pid(marker_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            marker,
        ],
    );
    let marker_sent = scenario.drive_until_exits(std::slice::from_ref(&marker_sender));
    let marker_sent = envelope_fields(marker_sent.value(&marker_sender), "marker_sent", 4);
    assert_eq!(marker_sent[2], Value::Pid(target.clone()));
    assert_eq!(marker_sent[3], Value::atom("after_request_cutoff"));

    let exits = scenario.drive_until_exits(&[
        requester.clone(),
        reply_observer.clone(),
        marker_observer.clone(),
    ]);
    assert_eq!(exits.value(&requester), exits.value(&reply_observer));
    let reply = envelope_fields(exits.value(&requester), "process_info_reply", 4);
    assert_eq!(reply[1], Value::Pid(requester));
    assert_eq!(reply[2], Value::Pid(target.clone()));
    assert_waiting_snapshot(&reply[3]);

    let marker_ack = envelope_fields(exits.value(&marker_observer), "target_marker", 3);
    assert_eq!(marker_ack[1], Value::Pid(target.clone()));
    assert_eq!(marker_ack[2], Value::atom("after_request_cutoff"));
    assert_eq!(
        scenario.schedulers[TARGET_HOME]
            .test_with_resident(&target, |process| process.status.clone()),
        Some(ProcessStatus::Waiting)
    );
}

#[test]
fn caller_ingress_reply_preserves_an_earlier_caller_mailbox_message() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_with_prequeued_marker",
        vec![
            EtfTerm::Pid(observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            info_items(),
            atom("before_reply"),
        ],
    );
    scenario.drive_until_query_waiting(&requester);

    let exits = scenario.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));
    let reply = envelope_fields(
        exits.value(&requester),
        "process_info_reply_with_caller_marker",
        6,
    );
    assert_eq!(reply[1], Value::Pid(requester));
    assert_eq!(reply[2], Value::Pid(target));
    assert_waiting_snapshot(&reply[3]);
    assert_eq!(reply[4], Value::atom("before_reply"));
    assert_eq!(reply[5], Value::atom("preserved"));
}

#[test]
fn same_sender_request_and_kill_order_is_observable_in_both_directions() {
    let mut request_first = Scenario::new();
    let target = request_first.spawn_target();
    let observer = request_first.spawn_observer();
    let requester = request_first.spawn_fixture(
        CALLER_HOME,
        "request_then_kill",
        vec![
            EtfTerm::Pid(observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            info_items(),
        ],
    );
    request_first.drive_until_query_waiting(&requester);
    let exits = request_first.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));
    let reply = envelope_fields(exits.value(&requester), "request_then_kill_reply", 5);
    assert_eq!(reply[1], Value::Pid(requester));
    assert_eq!(reply[2], Value::Pid(target.clone()));
    assert_waiting_snapshot(&reply[3]);
    assert_eq!(reply[4], Value::atom("true"));
    request_first.drive_until_absent(TARGET_HOME, &target);

    let mut kill_first = Scenario::new();
    let target = kill_first.spawn_target();
    let observer = kill_first.spawn_observer();
    let requester = kill_first.spawn_fixture(
        CALLER_HOME,
        "kill_then_request",
        vec![
            EtfTerm::Pid(observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            info_items(),
        ],
    );
    kill_first.drive_until_query_waiting(&requester);
    let exits = kill_first.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));
    let reply = envelope_fields(exits.value(&requester), "kill_then_request_reply", 5);
    assert_eq!(reply[1], Value::Pid(requester));
    assert_eq!(reply[2], Value::Pid(target.clone()));
    assert_eq!(reply[3], Value::atom("true"));
    assert_eq!(reply[4], Value::atom("undefined"));
    kill_first.drive_until_absent(TARGET_HOME, &target);
}

#[test]
fn dead_target_returns_undefined_and_dead_requester_leaves_no_reply_root() {
    let mut dead_target = Scenario::new();
    let target = dead_target.spawn_target();
    let kill_observer = dead_target.spawn_observer();
    let killer = dead_target.spawn_fixture(
        CALLER_HOME,
        "killer",
        vec![
            EtfTerm::Pid(kill_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
        ],
    );
    dead_target.drive_until_exits(&[killer, kill_observer]);
    dead_target.drive_until_absent(TARGET_HOME, &target);

    let reply_observer = dead_target.spawn_observer();
    let requester = dead_target.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            EtfTerm::Pid(reply_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            info_items(),
        ],
    );
    let exits = dead_target.drive_until_exits(&[requester.clone(), reply_observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&reply_observer));
    let reply = envelope_fields(exits.value(&requester), "process_info_reply", 4);
    assert_eq!(reply[1], Value::Pid(requester));
    assert_eq!(reply[2], Value::Pid(target));
    assert_eq!(reply[3], Value::atom("undefined"));

    let mut dead_requester = Scenario::new();
    let target = dead_requester.spawn_target();
    let abandoned_reply = dead_requester.spawn_observer();
    let requester = dead_requester.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            EtfTerm::Pid(abandoned_reply.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            info_items(),
        ],
    );
    dead_requester.drive_until_query_waiting(&requester);

    let kill_observer = dead_requester.spawn_observer();
    let killer = dead_requester.spawn_fixture(
        CALLER_HOME,
        "killer",
        vec![
            EtfTerm::Pid(kill_observer.to_erly()),
            EtfTerm::Pid(requester.to_erly()),
        ],
    );
    dead_requester.drive_home_until_exits(CALLER_HOME, &[killer, kill_observer]);
    dead_requester.drive_until_absent(CALLER_HOME, &requester);
    dead_requester.settle(128);

    assert_eq!(
        dead_requester.schedulers[CALLER_HOME]
            .test_with_resident(&abandoned_reply, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
        "a dead requester cannot publish its fixture reply envelope"
    );
    let conserved = dead_requester.schedulers[TARGET_HOME]
        .test_with_resident(&target, |process| {
            (
                process.status.clone(),
                process.pending_introspect_is_empty(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::ResidentIntrospectSource),
            )
        })
        .expect("live target remains resident after serving a dead requester");
    assert_eq!(conserved, (ProcessStatus::Waiting, true, 0));
}

#[test]
fn hibernated_and_suspended_targets_serve_without_running_user_code() {
    let mut hibernated = Scenario::new();
    let target = hibernated.spawn_hibernated_target();
    let reply = run_probe(
        &mut hibernated,
        &target,
        atom_list(&[
            "current_function",
            "current_stacktrace",
            "status",
            "message_queue_len",
        ]),
    );
    let reply = envelope_fields(&reply, "process_info_reply", 4);
    assert_eq!(reply[2], Value::Pid(target.clone()));
    let fields = proper_list(&reply[3]);
    assert_eq!(fields.len(), 4);
    assert_eq!(
        fields[0],
        &Value::tuple(vec![
            Value::atom("current_function"),
            Value::tuple(vec![
                Value::atom("erlang"),
                Value::atom("hibernate"),
                Value::Small(3),
            ]),
        ])
    );
    assert_eq!(
        fields[1],
        &Value::tuple(vec![Value::atom("current_stacktrace"), Value::Nil])
    );
    assert_eq!(
        fields[2],
        &Value::tuple(vec![Value::atom("status"), Value::atom("waiting")])
    );
    assert_eq!(
        fields[3],
        &Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(0),])
    );
    assert_eq!(
        hibernated.schedulers[TARGET_HOME]
            .test_with_resident(&target, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
        "introspection does not dispatch a hibernated target's resume MFA"
    );

    let mut suspended = Scenario::new();
    let target = suspended.spawn_target();
    let observer = suspended.spawn_observer();
    let requester = suspended.spawn_fixture(
        CALLER_HOME,
        "suspend_then_probe",
        vec![
            EtfTerm::Pid(observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            info_items(),
        ],
    );
    let exits = suspended.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));
    let reply = envelope_fields(exits.value(&requester), "suspend_then_probe_reply", 5);
    assert_eq!(reply[1], Value::Pid(requester));
    assert_eq!(reply[2], Value::Pid(target.clone()));
    assert_eq!(reply[3], Value::atom("true"));
    let fields = proper_list(&reply[4]);
    assert_eq!(
        fields[0],
        &Value::tuple(vec![Value::atom("status"), Value::atom("suspended")])
    );
    assert_eq!(
        fields[1],
        &Value::tuple(vec![Value::atom("messages"), Value::Nil])
    );
    assert_eq!(
        fields[2],
        &Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(0),])
    );
    // The reply captured suspension while the requester still held it. Its
    // subsequent terminal releases that exact hold, as OTP's suspend-monitor
    // demonitor does; the empty target then parks in its ordinary receive.
    assert_eq!(
        suspended.schedulers[TARGET_HOME].test_with_resident(&target, |process| {
            (
                process.status.clone(),
                process.suspend_count(),
                process.has_suspend_hold(),
                process.inbox.message_len(),
            )
        }),
        Some((ProcessStatus::Waiting, 0, false, 0)),
        "the suspender's terminal releases its hold without delivering user work"
    );
}

#[test]
fn sensitive_list_scrubs_messages_queue_length_and_dictionary_only_together() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_sensitive_target();
    let reply = run_probe(
        &mut scenario,
        &target,
        atom_list(&[
            "messages",
            "message_queue_len",
            "dictionary",
            "max_heap_size",
        ]),
    );
    let reply = envelope_fields(&reply, "process_info_reply", 4);
    let fields = proper_list(&reply[3]);
    assert_eq!(fields.len(), 4);
    assert_eq!(
        fields[0],
        &Value::tuple(vec![Value::atom("messages"), Value::Nil])
    );
    assert_eq!(
        fields[1],
        &Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(0),]),
        "OTP caches zero after a sensitive messages item in the same request"
    );
    assert_eq!(
        fields[2],
        &Value::tuple(vec![Value::atom("dictionary"), Value::Nil])
    );
    let Value::Tuple(max_heap_size) = fields[3] else {
        panic!("max_heap_size reply must be a pair: {:?}", fields[3]);
    };
    assert_eq!(max_heap_size[0], Value::atom("max_heap_size"));
    assert_eq!(
        map_value(&max_heap_size[1], "error_logger"),
        &Value::atom("true")
    );
    assert_eq!(
        map_value(&max_heap_size[1], "include_shared_binaries"),
        &Value::atom("false")
    );
    assert_eq!(map_value(&max_heap_size[1], "kill"), &Value::atom("true"));
    assert_eq!(map_value(&max_heap_size[1], "size"), &Value::Small(0));

    let singleton = run_probe(&mut scenario, &target, atom("message_queue_len"));
    let singleton = envelope_fields(&singleton, "process_info_reply", 4);
    assert_eq!(
        singleton[3],
        Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(1),]),
        "without a messages item, OTP reports the sensitive target's physical queue length"
    );
}

#[test]
fn selected_save_calls_records_real_external_calls_in_process_info() {
    // The first exported call selects its old recording route before the
    // self-enable scheduling checkpoint; the second marker and query record.
    let table = fixture_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &table).expect("lower save_calls fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate save_calls fixture");
    let pid = scheduler.spawn_activated_module(
        owner,
        dreamvm_sched::EntryPoint {
            function: scheduler
                .atom_table()
                .intern("save_calls_consumer")
                .expect("intern save_calls entry"),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let value = (0..DRIVE_BUDGET)
        .find_map(|_| match scheduler.run_one() {
            RunResult::Exited(exit, SchedulerExitReason::Normal, value) if exit == pid => {
                Some(value)
            }
            RunResult::Exception(exit, SchedulerRunError::OwnedUncaughtException(error))
                if exit == pid =>
            {
                let (_, flags, reason, _) = error.into_parts();
                panic!(
                    "selected save_calls caller raised: flags={flags:?} reason={:?}",
                    decode_owned(reason),
                )
            }
            RunResult::Exception(exit, error) if exit == pid => {
                panic!("selected save_calls caller raised framework error: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected save_calls caller")
            }
            _ => None,
        })
        .expect("selected save_calls caller exits within its scheduler budget");
    let decoded = decode_owned(value);
    assert_eq!(
        decoded,
        Value::tuple(vec![
            Value::atom("last_calls"),
            Value::Cons(
                Box::new(Value::tuple(vec![
                    Value::atom("process_flag_selected"),
                    Value::atom("save_calls_mark"),
                    Value::Small(1),
                ])),
                Box::new(Value::Cons(
                    Box::new(Value::tuple(vec![
                        Value::atom("erlang"),
                        Value::atom("process_info"),
                        Value::Small(2),
                    ])),
                    Box::new(Value::Nil),
                )),
            ),
        ]),
        "process_info(last_calls) matches the original pinned self-enable fixture",
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn process_info_promotion_refusal_retains_exact_request_and_source() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            EtfTerm::Pid(observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            atom_list(&["heap_size", "reductions", "message_queue_len", "messages"]),
        ],
    );
    scenario.drive_until_query_waiting(&requester);
    assert_eq!(
        scenario.schedulers[CALLER_HOME]
            .test_with_resident(&requester, |process| process.pending_trap.is_some()),
        Some(false)
    );

    // Publish a second real query before the ordinary suffix. Retry must
    // finish both snapshots before the marker and stop can enter observation.
    // If bytecode consumes the marker first, stop remains queued or retires
    // the target instead of letting it return to an indistinguishable wait.
    let second_observer = scenario.spawn_observer();
    let second_requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            EtfTerm::Pid(second_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            atom_list(&["message_queue_len", "status", "messages"]),
        ],
    );
    scenario.drive_until_query_waiting(&second_requester);

    // Drive only the producer home until the same real sender has published
    // both ordinary messages. The target cannot consume either during setup.
    let marker_observer = scenario.spawn_observer();
    let marker_sender = scenario.spawn_fixture(
        CALLER_HOME,
        "marker_then_stop",
        vec![
            EtfTerm::Pid(marker_observer.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            atom("after_refused_snapshot"),
        ],
    );
    let marker_sent =
        scenario.drive_home_until_exits(CALLER_HOME, std::slice::from_ref(&marker_sender));
    let marker_sent = envelope_fields(
        marker_sent.value(&marker_sender),
        "marker_then_stop_sent",
        4,
    );
    assert_eq!(marker_sent[2], Value::Pid(target.clone()));
    assert_eq!(marker_sent[3], Value::atom("after_refused_snapshot"));

    // Freeze only after the real producers have published their inputs.
    // Refusal may advance to its recorded deadline; committed replies and the
    // captured suffix must then finish without a timed retry hiding progress.
    let clock = scenario.schedulers[TARGET_HOME].enable_virtual_clock();
    clock.freeze();
    let mut original_source = None;
    let mut original_heap = None;
    let mut original_reductions = None;
    for _ in 0..2 {
        if let Some(delay) = scenario.schedulers[TARGET_HOME].time_until_next_timer() {
            clock.advance(delay);
        }
        dreamvm_term::arm_shared_root_publication_fault_after(1);
        let scheduler = &mut scenario.schedulers[TARGET_HOME];
        // Admit every queued sibling notice, then drain one actual resident
        // Action frontier and one GeneralService pass. The host bench seam
        // omits Action draining, while run_one may immediately retry a
        // refused service before returning.
        while scheduler.test_drain_scheduler_inbox() {}
        scheduler.test_drain_resident_actions_and_services();
        assert!(
            !dreamvm_term::shared_root_publication_fault_is_armed(),
            "the actual result promotion reaches the armed root-publication refusal"
        );
        assert!(
            scenario.schedulers[TARGET_HOME].test_has_resident_introspect_source(&target),
            "the same installed source survives off-lease refusal"
        );
        let (source, reductions) = scenario.schedulers[TARGET_HOME]
            .test_with_resident(&target, |process| {
                let pending = &process.rare_opt().unwrap().pending_introspect;
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].observed_status, Some(ProcessStatus::Waiting));
                assert_eq!(pending[0].reply.destination_pid(), &requester);
                assert!(pending[0].reply.is_process_info_message());
                (
                    pending[0]
                        .items
                        .selected_owned_source()
                        .expect("the real key list retains its exact source"),
                    process.reductions,
                )
            })
            .unwrap();
        assert_eq!(
            scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| (
                process.inbox.message_len(),
                process.pending_message_len(),
                process.has_staged_arrival(),
            )),
            Some((0, 2, true)),
            "the original request cutoff retains both exact uninstalled successors"
        );
        let heap = scenario.schedulers[TARGET_HOME]
            .test_selected_process_heap_observation(&target)
            .unwrap();
        let heap = (
            heap.heap_size,
            heap.total_heap_size,
            heap.live_words,
            heap.heap_bytes,
            heap.minor_gcs,
        );
        if let Some(original) = &original_source {
            assert!(
                source.has_same_retained_root(original),
                "retry preserves source identity rather than rebuilding its graph"
            );
            assert_eq!(
                Some(heap),
                original_heap,
                "refused promotion cannot reimport or collect the observed target heap"
            );
            assert_eq!(
                Some(reductions),
                original_reductions,
                "retry cannot execute target code or spend a later target operation"
            );
        } else {
            original_source = Some(source);
            original_heap = Some(heap);
            original_reductions = Some(reductions);
        }
        assert_eq!(
            scenario.schedulers[CALLER_HOME].test_with_resident(&requester, |process| (
                process.status.clone(),
                process.inbox.message_len()
            )),
            Some((ProcessStatus::Waiting, 0)),
            "no partial ordinary reply is published"
        );
    }
    let refusal_delay = scenario.schedulers[TARGET_HOME]
        .time_until_next_timer()
        .expect("the genuine second promotion refusal retains its retry deadline");
    assert!(
        !refusal_delay.is_zero(),
        "an uncommitted reply keeps refusal backoff even with another staged query"
    );
    clock.advance(refusal_delay);
    // There is no further clock advance: successful reply publication must
    // immediately retain Service for the next query and ordinary suffix.
    let exits = scenario.drive_until_exits(&[
        requester.clone(),
        observer.clone(),
        second_requester.clone(),
        second_observer.clone(),
        marker_observer.clone(),
        target.clone(),
    ]);
    assert!(clock.is_frozen(), "completion never enables timed retry");
    let marker_ack = envelope_fields(exits.value(&marker_observer), "target_marker", 3);
    assert_eq!(marker_ack[1], Value::Pid(target.clone()));
    assert_eq!(marker_ack[2], Value::atom("after_refused_snapshot"));
    assert_eq!(exits.value(&requester), exits.value(&observer));
    let reply = envelope_fields(exits.value(&requester), "process_info_reply", 4);
    let rows = proper_list(&reply[3]);
    assert_eq!(rows.len(), 4);
    assert_eq!(
        *process_info_row_value(rows[0], "heap_size"),
        Value::Small(original_heap.unwrap().0 as i64)
    );
    assert_eq!(
        *process_info_row_value(rows[1], "reductions"),
        Value::Small(original_reductions.unwrap() as i64)
    );
    assert_eq!(
        *process_info_row_value(rows[2], "message_queue_len"),
        Value::Small(0),
        "successful promotion keeps the later ordinary suffix outside the cutoff"
    );
    assert_eq!(
        exits.value(&second_requester),
        exits.value(&second_observer)
    );
    let second_reply = envelope_fields(exits.value(&second_requester), "process_info_reply", 4);
    assert_eq!(second_reply[1], Value::Pid(second_requester));
    assert_eq!(second_reply[2], Value::Pid(target.clone()));
    let second_rows = proper_list(&second_reply[3]);
    assert_eq!(second_rows.len(), 3);
    assert_eq!(
        *process_info_row_value(second_rows[0], "message_queue_len"),
        Value::Small(0),
        "the next accepted query also precedes its ordinary successor"
    );
    assert_eq!(
        *process_info_row_value(second_rows[1], "status"),
        Value::atom("waiting")
    );
    assert_eq!(*process_info_row_value(rows[3], "messages"), Value::Nil);
    assert_eq!(
        *process_info_row_value(second_rows[2], "messages"),
        Value::Nil
    );
    assert_eq!(exits.value(&target), &Value::atom("ok"));
    assert!(!scenario.schedulers[TARGET_HOME].test_contains_resident(&target));
    assert!(!scenario.schedulers[TARGET_HOME].test_has_resident_introspect_source(&target));
    assert_eq!(
        scenario.schedulers[TARGET_HOME]
            .test_with_resident(&target, |process| process.pending_introspect_is_empty()),
        None,
        "the target's exact normal terminal retires every pending request owner"
    );
}

/// The source fixture also remains the pinned-OTP oracle for caller item
/// deduplication, empty lists and non-tail foreign return charging.
#[test]
fn no_force_foreign_process_info_receipts_match_pinned_otp() {
    process_info_contract_matches_pinned_otp("foreign_query_contract");
}

#[test]
fn no_force_pending_process_info_initial_call_matches_pinned_otp() {
    process_info_contract_matches_pinned_otp("pending_initial_call_contract");
}

#[cfg(feature = "test-observability")]
#[test]
fn no_force_foreign_process_info_reads_offline_never_run_target_at_zero() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_fixture_with_opts(
        TARGET_HOME,
        "await_one",
        vec![],
        SpawnOpts {
            scheduler_binding: core::num::NonZeroUsize::new(2),
            ..SpawnOpts::default()
        },
    );
    scenario.schedulers[CALLER_HOME]
        .vm_registries()
        .online_schedulers
        .store(1, Ordering::Relaxed);
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![EtfTerm::Pid(target.to_erly()), atom("reductions")],
    );
    scenario.drive_until_query_waiting(&requester);
    assert!(scenario.schedulers[CALLER_HOME].test_at_process_info_owner_query_boundary(&requester));
    assert_eq!(
        scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| (
            process.reductions,
            process.pending_signal_len()
        )),
        Some((0, 0))
    );
    let _ = scenario.schedulers[TARGET_HOME].run_one();
    let exits = scenario.drive_home_until_exits(CALLER_HOME, std::slice::from_ref(&requester));
    assert_eq!(
        exits.value(&requester),
        &Value::tuple(vec![Value::atom("reductions"), Value::Small(0)])
    );
    assert_eq!(
        scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| (
            process.reductions,
            process.pending_signal_len()
        )),
        Some((0, 0)),
        "the query neither executes the offline target nor adds its own signal unit"
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn no_force_foreign_process_info_pending_arrival_uses_original_counted_signal() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_fixture_with_opts(
        TARGET_HOME,
        "await_one",
        vec![],
        SpawnOpts {
            scheduler_binding: core::num::NonZeroUsize::new(2),
            ..SpawnOpts::default()
        },
    );
    scenario.schedulers[CALLER_HOME]
        .vm_registries()
        .online_schedulers
        .store(1, Ordering::Relaxed);
    let sender = scenario.spawn_fixture(
        CALLER_HOME,
        "marker",
        vec![
            EtfTerm::Pid(target.to_erly()),
            EtfTerm::Pid(target.to_erly()),
            atom("queued"),
        ],
    );
    scenario.drive_home_until_exits(CALLER_HOME, std::slice::from_ref(&sender));
    assert_eq!(
        scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| (
            process.reductions,
            process.inbox.message_len(),
            process
                .generation_claim()
                .is_some_and(|claim| claim.has_staged_arrival()),
        )),
        Some((0, 0, true)),
        "the ordinary arrival is still unclaimed shared ingress"
    );
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![
            EtfTerm::Pid(target.to_erly()),
            atom_list(&["reductions", "message_queue_len"]),
        ],
    );
    scenario.drive_until_query_waiting(&requester);
    assert!(scenario.schedulers[CALLER_HOME].test_at_process_info_owner_query_boundary(&requester));
    let _ = scenario.schedulers[TARGET_HOME].run_one();
    for _ in 0..DRIVE_BUDGET {
        if scenario.schedulers[CALLER_HOME].test_at_process_info_receive_boundary(&requester) {
            break;
        }
        let _ = scenario.schedulers[CALLER_HOME].run_one();
    }
    assert!(
        scenario.schedulers[CALLER_HOME].test_at_process_info_receive_boundary(&requester),
        "an ordinary queued arrival rejects the shortcut and enters the original await_result"
    );
    let exits = scenario.drive_until_exits(std::slice::from_ref(&requester));
    assert_eq!(
        exits.value(&requester),
        &Value::list(vec![
            Value::tuple(vec![Value::atom("reductions"), Value::Small(1)]),
            Value::tuple(vec![Value::atom("message_queue_len"), Value::Small(1)]),
        ])
    );
    assert_eq!(
        scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| (
            process.reductions,
            process.inbox.message_len()
        )),
        Some((1, 1)),
        "offline signal service counts the real query and leaves ordinary mail unread"
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn no_force_foreign_process_info_keeps_old_inner_mail_and_frozen_reply_on_refusal() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_sensitive_target();
    let before = scenario.schedulers[TARGET_HOME]
        .test_with_resident(&target, |process| {
            (
                process.reductions,
                process.inbox.message_len(),
                process.inbox.inner_message_count(),
            )
        })
        .unwrap();
    assert_eq!(
        (before.1, before.2),
        (1, 1),
        "the original target has fetched its unmatched inner message"
    );
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![EtfTerm::Pid(target.to_erly()), atom("reductions")],
    );
    scenario.drive_until_query_waiting(&requester);
    assert!(scenario.schedulers[CALLER_HOME].test_at_process_info_owner_query_boundary(&requester));
    let original_allowance = scenario.schedulers[CALLER_HOME]
        .test_process_info_probe_allowance(&requester)
        .unwrap();
    assert!(original_allowance.1);
    let _ = scenario.schedulers[TARGET_HOME].run_one();
    scenario.schedulers[CALLER_HOME].test_refuse_process_info_probe_install_once();
    let _ = scenario.schedulers[CALLER_HOME].run_one();
    let (frozen, allowance, open) = scenario.schedulers[CALLER_HOME]
        .test_process_info_probe_frozen_result(&requester)
        .expect("the refused original result stays in its materialization purpose");
    assert_eq!(
        (allowance, open),
        original_allowance,
        "private owner service and refusal cannot refill or debit the caller's logical allowance"
    );
    assert_eq!(
        decode_owned(frozen.clone()),
        Value::tuple(vec![
            Value::atom("reductions"),
            Value::Small(before.0 as i64)
        ])
    );
    assert_eq!(
        scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| (
            process.reductions,
            process.inbox.message_len(),
            process.inbox.inner_message_count(),
        )),
        Some(before),
        "old inner mail alone neither forces a counted signal nor advances target bytecode"
    );
    // Change the actual target after its successful snapshot. Caller retry must
    // install that same detached value even when no target remains to query.
    scenario.schedulers[TARGET_HOME].terminate_process(&target, dreamvm_process::ExitReason::Kill);
    scenario.drive_until_absent(TARGET_HOME, &target);
    let retained = scenario.schedulers[CALLER_HOME]
        .test_process_info_probe_frozen_result(&requester)
        .unwrap();
    assert!(frozen.has_same_retained_root(&retained.0));
    assert_eq!(
        (retained.1, retained.2),
        (allowance, true),
        "unrelated target retirement cannot refill or debit the stopped caller"
    );
    let exits = scenario.drive_home_until_exits(CALLER_HOME, std::slice::from_ref(&requester));
    assert_eq!(exits.value(&requester), &decode_owned(frozen));
}

#[cfg(feature = "test-observability")]
#[test]
fn no_force_foreign_process_info_retires_late_completion_for_dead_caller() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let before = scenario.schedulers[TARGET_HOME]
        .test_with_resident(&target, |process| process.reductions)
        .unwrap();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![EtfTerm::Pid(target.to_erly()), atom("reductions")],
    );
    scenario.drive_until_query_waiting(&requester);
    assert!(scenario.schedulers[CALLER_HOME].test_at_process_info_owner_query_boundary(&requester));
    scenario.schedulers[CALLER_HOME]
        .terminate_process(&requester, dreamvm_process::ExitReason::Kill);
    scenario.drive_until_absent(CALLER_HOME, &requester);
    let _ = scenario.schedulers[TARGET_HOME].run_one();
    scenario.settle(8);
    assert!(!scenario.schedulers[CALLER_HOME].test_contains_resident(&requester));
    assert_eq!(
        scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| (
            process.reductions,
            process.pending_introspect_is_empty(),
            process
                .execution_root_counts()
                .get(ProcessExecutionRootKind::ResidentIntrospectSource),
        )),
        Some((before, true, 0)),
        "a rejected private reply creates no target signal or resident source owner"
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn no_force_foreign_process_info_retired_owner_query_returns_to_original_signal() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_fixture_with_opts(
        TARGET_HOME,
        "await_one",
        vec![],
        SpawnOpts {
            scheduler_binding: core::num::NonZeroUsize::new(2),
            ..SpawnOpts::default()
        },
    );
    scenario.schedulers[CALLER_HOME]
        .vm_registries()
        .online_schedulers
        .store(1, Ordering::Relaxed);
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![EtfTerm::Pid(target.to_erly()), atom("reductions")],
    );
    scenario.drive_until_query_waiting(&requester);
    assert!(scenario.schedulers[CALLER_HOME].test_at_process_info_owner_query_boundary(&requester));
    assert!(
        scenario.schedulers[TARGET_HOME].test_discard_process_info_probe_query(),
        "the actual queued input retires before any target loan"
    );
    for _ in 0..DRIVE_BUDGET {
        if scenario.schedulers[CALLER_HOME].test_at_process_info_receive_boundary(&requester) {
            break;
        }
        let _ = scenario.schedulers[CALLER_HOME].run_one();
    }
    assert!(
        scenario.schedulers[CALLER_HOME].test_at_process_info_receive_boundary(&requester),
        "retired query custody wakes the original caller into the real ordered fallback"
    );
    let exits = scenario.drive_until_exits(std::slice::from_ref(&requester));
    assert_eq!(
        exits.value(&requester),
        &Value::tuple(vec![Value::atom("reductions"), Value::Small(1)])
    );
    assert_eq!(
        scenario.schedulers[TARGET_HOME].test_with_resident(&target, |process| process.reductions),
        Some(1),
        "only the fallback's real introspection signal is charged"
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn no_force_foreign_process_info_target_retirement_before_owner_loan_is_undefined() {
    let mut scenario = Scenario::new();
    let target = scenario.spawn_target();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe_tail",
        vec![EtfTerm::Pid(target.to_erly()), atom("reductions")],
    );
    scenario.drive_until_query_waiting(&requester);
    assert!(scenario.schedulers[CALLER_HOME].test_at_process_info_owner_query_boundary(&requester));
    scenario.schedulers[TARGET_HOME].terminate_process(&target, dreamvm_process::ExitReason::Kill);
    scenario.drive_until_absent(TARGET_HOME, &target);
    let exits = scenario.drive_until_exits(std::slice::from_ref(&requester));
    assert_eq!(exits.value(&requester), &Value::atom("undefined"));
}
