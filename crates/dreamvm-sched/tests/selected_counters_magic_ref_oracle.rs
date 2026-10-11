//! Real-BEAM oracle for the selected `counters` MagicRef vertical.
//!
//! Every result is produced by the pinned-OTP fixture through the production
//! selected stateless-BIF path. The test-only retry seam acts only after the
//! callback and reduction charge have installed their once-only terminal.

#![cfg(feature = "test-observability")]

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{
    BifTable, test_selected_fixed_ok_mutation_admission, test_take_selected_counters_observation,
};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ProcessPriority, ProcessStatus, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{BifResolver, Pid as DreamPid, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const DRIVE_BUDGET: usize = 4_000;
const FIXTURE: &str = "selected_counters_magic_ref";
const CALLER_HOME: usize = 0;
const TARGET_HOME: usize = 1;

type LocalPidKey = (u32, u32);
type Placement = Arc<Mutex<HashMap<LocalPidKey, usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the counters placement table contains only local pids")
}

fn fixture_bif_table() -> BifTable {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    for (function, arity) in [
        ("new", 2),
        ("get", 2),
        ("add", 3),
        ("sub", 3),
        ("put", 3),
        ("info", 1),
    ] {
        assert!(
            table
                .resolve_bif(
                    &Atom::known("counters"),
                    &Atom::from_utf8(function.as_bytes()).unwrap(),
                    arity,
                )
                .is_some(),
            "the selected registry must own counters:{function}/{arity}",
        );
    }
    assert!(
        table
            .resolve_process_bif_index(
                &Atom::known("erts_internal"),
                &Atom::known("request_system_task"),
                3,
            )
            .is_some(),
        "the forced-GC fixture uses the real selected system-task row",
    );

    table
}

struct CrossScenario {
    schedulers: Vec<Scheduler>,
    placement: Placement,
    module: Arc<ActivatedExecutionModule>,
}

impl CrossScenario {
    fn new() -> Self {
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut primary =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let module = primary
            .activate_portable_module(Arc::new(module))
            .expect("activate selected counters fixture");
        let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
        let resolver_placement = Arc::clone(&placement);
        let identity_domain = primary.vm_identity_domain().clone();
        let schedulers = SchedulerSet::build_with_home_of(
            primary,
            2,
            Arc::new(move |pid| {
                *resolver_placement
                    .lock()
                    .expect("placement table poisoned")
                    .get(&local_pid_key(pid, &identity_domain))
                    .unwrap_or(&CALLER_HOME)
            }),
        )
        .into_schedulers();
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

    fn spawn(
        &mut self,
        home: usize,
        function: &str,
        args: Vec<EtfTerm>,
        opts: SpawnOpts,
    ) -> DreamPid {
        let function = self.schedulers[home]
            .atom_table()
            .intern(function)
            .expect("intern counters fixture function");
        let entry = self.schedulers[home]
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare selected counters fixture arguments");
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

    fn drive_until_status(&mut self, home: usize, pid: &DreamPid, wanted: ProcessStatus) {
        for _ in 0..DRIVE_BUDGET {
            if self.schedulers[home]
                .test_with_resident(pid, |process| process.status.clone())
                .is_some_and(|status| status == wanted)
            {
                return;
            }
            match self.schedulers[home].run_one() {
                RunResult::Exception(exited, error) if &exited == pid => {
                    panic!("counters fixture raised before {wanted:?}: {error:?}")
                }
                RunResult::Exited(exited, reason, _) if &exited == pid => {
                    panic!("counters fixture exited before {wanted:?}: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while waiting for counters fixture")
                }
                _ => {}
            }
        }
        panic!("counters fixture did not reach {wanted:?}")
    }

    fn drive_until_exits(&mut self, awaited: &[DreamPid]) -> Vec<(DreamPid, EtfTerm)> {
        let mut exits = Vec::new();
        for _ in 0..DRIVE_BUDGET {
            for scheduler in &mut self.schedulers {
                match scheduler.run_one() {
                    RunResult::Exited(pid, reason, value)
                        if awaited.iter().any(|awaited| awaited == &pid) =>
                    {
                        assert!(matches!(reason, SchedulerExitReason::Normal));
                        if exits.iter().all(|(exited, _)| exited != &pid) {
                            exits.push((
                                pid,
                                dreamvm_etf::owned_to_etf(value)
                                    .expect("cross-home counters result projects to ETF"),
                            ));
                        }
                    }
                    RunResult::Exception(pid, error)
                        if awaited.iter().any(|awaited| awaited == &pid) =>
                    {
                        panic!("cross-home counters fixture raised: {error:?}")
                    }
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("node terminated while driving counters fixture")
                    }
                    _ => {}
                }
            }
            if awaited
                .iter()
                .all(|pid| exits.iter().any(|(exited, _)| exited == pid))
            {
                return exits;
            }
        }
        panic!("cross-home counters fixtures did not exit")
    }
}

fn exit_value<'a>(exits: &'a [(DreamPid, EtfTerm)], pid: &DreamPid) -> &'a EtfTerm {
    &exits
        .iter()
        .find(|(exited, _)| exited == pid)
        .unwrap_or_else(|| panic!("missing counters fixture exit for {pid:?}"))
        .1
}

fn lower_fixture(bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected_counters_magic_ref.beam");
    lower(&repr, bifs).expect("lower selected counters fixture")
}

struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate selected counters fixture");
        Self { scheduler, module }
    }

    fn spawn(&mut self, function: &str, args: Vec<EtfTerm>) -> DreamPid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern fixture function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare selected counters fixture entry");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.module), entry, SpawnOpts::default())
    }

    fn drive_until_once_terminal(&mut self, pid: &DreamPid) -> (usize, i32, bool) {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(exited, reason, _) if &exited == pid => {
                    panic!("counters fixture exited before retry observation: {reason:?}")
                }
                RunResult::Exception(exited, error) if &exited == pid => {
                    panic!("counters fixture raised before retry observation: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated during counters retry observation")
                }
                _ => {}
            }
            if let Some(observation) = self.scheduler.test_selected_once_terminal_observation(pid) {
                return observation;
            }
        }
        panic!("counters fixture did not retain its once-only terminal")
    }

    fn drive_until_exit(&mut self, pid: &DreamPid) -> EtfTerm {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(exited, reason, value) if &exited == pid => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    return dreamvm_etf::owned_to_etf(value)
                        .expect("selected counters result projects to ETF");
                }
                RunResult::Exception(
                    exited,
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                ) if &exited == pid => {
                    let (class, _, reason, stack) = exception.into_parts();
                    panic!(
                        "counters fixture raised {class:?}: reason={:?} stack={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stack),
                    )
                }
                RunResult::Exception(exited, error) if &exited == pid => {
                    panic!("counters fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving counters fixture")
                }
                _ => {}
            }
        }
        panic!("counters fixture did not exit")
    }
}

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).unwrap())
}

fn run_pinned_otp(function: &str) -> Option<EtfTerm> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    let erl = otp.root().join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Result={FIXTURE}:{function}(), ok=file:write_file(\"/dev/stdout\",term_to_binary(Result)), halt().",
        fixture.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP counters oracle");
    assert!(
        output.status.success(),
        "OTP counters oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout)
            .expect("pinned OTP counters oracle emits one ETF term"),
    )
}

fn caught_exception_source_prefix(term: &EtfTerm) -> (&EtfTerm, &EtfTerm, &[EtfTerm]) {
    let EtfTerm::Tuple(fields) = term else {
        panic!("expected caught exception tuple, found {term:?}");
    };
    assert_eq!(fields.len(), 3, "caught exception includes class, reason, stack");
    let EtfTerm::List { elements, tail } = &fields[2] else {
        panic!("caught exception stack is not a list: {:?}", fields[2]);
    };
    assert_eq!(tail.as_ref(), &EtfTerm::Nil, "stack is a proper list");
    assert!(elements.len() >= 2, "stack includes BIF and fixture frames");
    (&fields[0], &fields[1], &elements[..2])
}

#[test]
fn fixed_ok_classifier_and_private_mutation_commit_are_exact() {
    test_selected_fixed_ok_mutation_admission();

    let table = fixture_bif_table();
    for (module, function, arity, expected) in [
        ("counters", "new", 2, None),
        ("counters", "get", 2, None),
        ("counters", "add", 3, Some("ok")),
        ("counters", "sub", 3, Some("ok")),
        ("counters", "put", 3, Some("ok")),
        ("counters", "info", 1, None),
        ("erlang", "is_pid", 1, None),
    ] {
        let bif = table
            .resolve_bif(
                &Atom::from_utf8(module.as_bytes()).unwrap(),
                &Atom::from_utf8(function.as_bytes()).unwrap(),
                arity,
            )
            .expect("classifier control row resolves");
        assert_eq!(
            table
                .selected_nonreplayable_fixed_return_atom(bif)
                .as_ref()
                .map(Atom::as_str),
            expected,
            "fixed return classifier for {module}:{function}/{arity}",
        );
    }
}

#[test]
fn rootless_new_retries_without_body_cost_or_allocation_replay() {
    assert_eq!(
        test_take_selected_counters_observation(),
        ([0; 6], [0; 6], 0, 0)
    );
    let mut scenario = Scenario::new();
    scenario
        .scheduler
        .test_force_selected_once_terminal_settlement_retry_after(0);
    let pid = scenario.spawn("retry_new", vec![]);
    let (roots, _reductions, materializer) = scenario.drive_until_once_terminal(&pid);
    assert_eq!(
        roots, 0,
        "the portable counters plan owns no execution root"
    );
    assert!(
        materializer,
        "the same resident retains settlement retry authority"
    );
    let first = test_take_selected_counters_observation();
    assert_eq!(first.0, [1, 0, 0, 0, 0, 0], "new/2 charges once");
    assert_eq!(first.1, [1, 0, 0, 0, 0, 0], "new/2 body runs once");
    assert_eq!(first.2, 1, "new/2 constructs one exact allocation");
    assert_eq!(first.3, 0, "the retained plan still owns that allocation");

    assert_eq!(scenario.drive_until_exit(&pid), EtfTerm::SmallInteger(0));
    let resumed = test_take_selected_counters_observation();
    assert_eq!(
        resumed.0,
        [0, 1, 0, 0, 0, 0],
        "settlement does not recharge new/2; the later get/2 charges once",
    );
    assert_eq!(
        resumed.1,
        [0, 1, 0, 0, 0, 0],
        "settlement does not reinvoke new/2; the later get/2 runs once",
    );
    assert_eq!(
        resumed.2, 0,
        "settlement does not reconstruct the allocation"
    );
    assert_eq!(
        resumed.3, 1,
        "the exited process retires that allocation once"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_selected_once_terminal_observation(&pid),
        None,
        "the exited resident retains no once terminal",
    );
}

#[test]
fn badoption_exception_retries_without_body_or_cost_replay() {
    assert_eq!(
        test_take_selected_counters_observation(),
        ([0; 6], [0; 6], 0, 0)
    );
    let mut scenario = Scenario::new();
    scenario
        .scheduler
        .test_force_selected_once_terminal_settlement_retry_after(0);
    let pid = scenario.spawn("retry_badopt", vec![]);
    let (roots, _, materializer) = scenario.drive_until_once_terminal(&pid);
    assert_eq!(roots, 0, "BadOption retains no execution root");
    assert!(materializer);
    let first = test_take_selected_counters_observation();
    assert_eq!(first.0, [1, 0, 0, 0, 0, 0]);
    assert_eq!(first.1, [1, 0, 0, 0, 0, 0]);
    assert_eq!(first.2, 0, "invalid options construct no allocation");

    let result = scenario.drive_until_exit(&pid);
    let EtfTerm::Tuple(fields) = &result else {
        panic!("expected caught BadOption tuple, found {result:?}");
    };
    assert_eq!(fields[0], atom("error"));
    assert_eq!(fields[1], atom("badarg"));
    let EtfTerm::Tuple(frame) = &fields[2] else {
        panic!("expected counters:new frame, found {:?}", fields[2]);
    };
    assert_eq!(frame[0], atom("counters"));
    assert_eq!(frame[1], atom("new"));
    let EtfTerm::List {
        elements: args,
        tail,
    } = &frame[2]
    else {
        panic!("expected original counters:new args, found {:?}", frame[2]);
    };
    assert_eq!(args, &[EtfTerm::SmallInteger(0), atom("bogus")]);
    assert_eq!(tail.as_ref(), &EtfTerm::Nil);
    let EtfTerm::List {
        elements: metadata,
        tail,
    } = &frame[3]
    else {
        panic!("expected frame metadata, found {:?}", frame[3]);
    };
    assert_eq!(tail.as_ref(), &EtfTerm::Nil);
    assert_eq!(metadata.len(), 1);
    let EtfTerm::Tuple(error_info) = &metadata[0] else {
        panic!("expected error_info tuple, found {:?}", metadata[0]);
    };
    assert_eq!(error_info[0], atom("error_info"));
    let EtfTerm::Map(error_info) = &error_info[1] else {
        panic!("expected error_info map, found {:?}", error_info[1]);
    };
    assert_eq!(
        error_info,
        &vec![
            (atom("cause"), atom("badopt")),
            (atom("module"), atom("erl_erts_errors")),
        ]
    );
    assert_eq!(
        test_take_selected_counters_observation(),
        ([0; 6], [0; 6], 0, 0)
    );
}

#[test]
fn direct_add_exception_retries_once_and_matches_pinned_otp() {
    assert_eq!(
        dreamvm_interp::test_take_direct_counters_add_exception_opcode_debit(),
        None
    );
    assert_eq!(
        test_take_selected_counters_observation(),
        ([0; 6], [0; 6], 0, 0)
    );
    assert_eq!(
        Scheduler::test_take_direct_counters_add_exception_retry_hits(),
        0
    );
    let Some(otp) = run_pinned_otp("retry_add_error") else {
        eprintln!("pinned OTP unavailable; direct counters:add error excluded precisely");
        return;
    };
    let mut scenario = Scenario::new();
    scenario
        .scheduler
        .test_force_selected_once_terminal_settlement_retry_after(0);
    let pid = scenario.spawn("retry_add_error", vec![]);
    let dream = scenario.drive_until_exit(&pid);
    // OTP enters this fixture through erl -eval; DREAM starts the exported
    // fixture directly. Keep the full stack in both terms and compare the
    // context-independent source prefix. OTP's counters.erl inlines
    // error_with_info/2 so the public counters:add/3 frame stays on top, and
    // OTP exception_SUITE's top_of_stacktrace case pins a BIF before its
    // caller. The next frame here is the fixture callsite; only the ambient
    // caller tail differs between these entry paths.
    let (dream_class, dream_reason, dream_frames) = caught_exception_source_prefix(&dream);
    let (otp_class, otp_reason, otp_frames) = caught_exception_source_prefix(&otp);
    assert_eq!(
        (dream_class, dream_reason, dream_frames),
        (otp_class, otp_reason, otp_frames),
        "exception class, reason, BIF and fixture frames match OTP; full stacks: DREAM={dream:?}, OTP={otp:?}",
    );
    let EtfTerm::Tuple(add_frame) = &dream_frames[0] else {
        panic!("expected public counters:add frame, found {:?}", dream_frames[0]);
    };
    assert_eq!(add_frame[0], atom("counters"));
    assert_eq!(add_frame[1], atom("add"));
    let EtfTerm::List { elements: args, tail } = &add_frame[2] else {
        panic!("counters:add frame lacks its original args: {add_frame:?}");
    };
    assert_eq!(tail.as_ref(), &EtfTerm::Nil);
    assert_eq!(args, &[atom("bogus"), EtfTerm::SmallInteger(0), atom("foo")]);
    let EtfTerm::Tuple(fixture_frame) = &dream_frames[1] else {
        panic!("expected fixture caller frame, found {:?}", dream_frames[1]);
    };
    assert_eq!(fixture_frame[0], atom(FIXTURE));
    assert_eq!(fixture_frame[1], atom("retry_add_error"));
    assert_eq!(
        Scheduler::test_take_direct_counters_add_exception_retry_hits(),
        1,
        "the forced retry occurred in direct counters:add exception settlement",
    );
    let (before_opcode_debit, after_opcode_debit, opcode_cost) =
        dreamvm_interp::test_take_direct_counters_add_exception_opcode_debit()
            .expect("the direct exception lender records its source debit");
    assert!(opcode_cost > 0);
    assert_eq!(
        after_opcode_debit,
        before_opcode_debit.saturating_sub(opcode_cost),
        "direct exception handoff pays the CallExt opcode exactly once",
    );
    let mut expected = [0; 6];
    expected[2] = 1;
    let observed = test_take_selected_counters_observation();
    assert_eq!(observed.0, expected, "direct add cost is charged once");
    assert_eq!(observed.1, expected, "direct add body runs once");
}

#[test]
fn get_and_info_snapshots_retry_without_body_or_cost_replay() {
    for (function, row) in [("retry_get", 1usize), ("retry_info", 5usize)] {
        assert_eq!(
            test_take_selected_counters_observation(),
            ([0; 6], [0; 6], 0, 0)
        );
        let mut scenario = Scenario::new();
        scenario
            .scheduler
            .test_force_selected_once_terminal_settlement_retry_after(1);
        let pid = scenario.spawn(function, vec![]);
        let (roots, _, materializer) = scenario.drive_until_once_terminal(&pid);
        assert_eq!(roots, 0, "the retained {function} snapshot is rootless");
        assert!(materializer);
        let first = test_take_selected_counters_observation();
        let mut expected = [0; 6];
        expected[0] = 1;
        expected[row] = 1;
        assert_eq!(first.0, expected, "{function} charges once before retry");
        assert_eq!(first.1, expected, "{function} body runs once before retry");
        assert_eq!(first.2, 1, "the setup new/2 constructs one allocation");
        assert_eq!(first.3, 0, "the retained holder still owns the allocation");

        let result = scenario.drive_until_exit(&pid);
        if function == "retry_get" {
            assert_eq!(result, EtfTerm::SmallInteger(0));
        } else {
            let EtfTerm::Map(info) = &result else {
                panic!("retry_info result is not a map");
            };
            assert_eq!(
                info.iter()
                    .find_map(|(key, value)| (key == &atom("size")).then_some(value)),
                Some(&EtfTerm::SmallInteger(1)),
            );
        }
        assert_eq!(
            test_take_selected_counters_observation(),
            ([0; 6], [0; 6], 0, 1),
            "{function} settlement neither reinvokes nor recharges",
        );
    }
}

#[test]
fn scheduler_teardown_retires_parked_rootless_magic_ref_once() {
    assert_eq!(
        test_take_selected_counters_observation(),
        ([0; 6], [0; 6], 0, 0)
    );
    let mut scenario = Scenario::new();
    scenario
        .scheduler
        .test_force_selected_once_terminal_settlement_retry_after(0);
    let pid = scenario.spawn("retry_new", vec![]);
    let (roots, _, materializer) = scenario.drive_until_once_terminal(&pid);
    assert_eq!(roots, 0);
    assert!(materializer);
    assert_eq!(
        test_take_selected_counters_observation(),
        ([1, 0, 0, 0, 0, 0], [1, 0, 0, 0, 0, 0], 1, 0),
        "the parked RootlessBuild owns one unpublished MagicRef",
    );

    drop(scenario);
    assert_eq!(
        test_take_selected_counters_observation(),
        ([0; 6], [0; 6], 0, 1),
        "scheduler teardown retires the retained MagicRef exactly once without replay",
    );
}

#[test]
fn all_six_counters_mfas_match_pinned_otp_locally() {
    assert_eq!(
        test_take_selected_counters_observation(),
        ([0; 6], [0; 6], 0, 0)
    );
    let Some(otp) = run_pinned_otp("local_all") else {
        eprintln!("pinned OTP unavailable; counters differential excluded precisely");
        return;
    };
    let mut scenario = Scenario::new();
    let pid = scenario.spawn("local_all", vec![]);
    let dream = scenario.drive_until_exit(&pid);

    let EtfTerm::Tuple(otp_fields) = &otp else {
        panic!("OTP local_all result is not a tuple: {otp:?}");
    };
    let EtfTerm::Tuple(dream_fields) = &dream else {
        panic!("DREAM local_all result is not a tuple: {dream:?}");
    };
    assert_eq!(otp_fields.len(), 7);
    assert_eq!(dream_fields.len(), 7);
    assert_eq!(
        &dream_fields[..6],
        &otp_fields[..6],
        "all representation-independent values match OTP",
    );
    assert!(
        erly_etf::term_to_i64(&otp_fields[6]).is_some_and(|memory| memory >= 0),
        "OTP reports nonnegative approximate memory",
    );
    assert!(
        erly_etf::term_to_i64(&dream_fields[6]).is_some_and(|memory| memory >= 0),
        "DREAM reports nonnegative representation-specific memory",
    );
    let expected = [2, 3, 3, 2, 2, 1];
    let (costs, bodies, _, _) = test_take_selected_counters_observation();
    assert_eq!(costs, expected, "ordinary counters calls charge once each");
    assert_eq!(bodies, expected, "ordinary counters callbacks run once each");
}

#[test]
fn every_counters_error_frame_matches_pinned_otp() {
    let Some(otp) = run_pinned_otp("errors") else {
        eprintln!("pinned OTP unavailable; counters error differential excluded precisely");
        return;
    };
    let mut scenario = Scenario::new();
    let pid = scenario.spawn("errors", vec![]);
    let dream = scenario.drive_until_exit(&pid);
    assert_eq!(
        dream, otp,
        "reason, original args, and error_info match OTP"
    );

    let EtfTerm::Tuple(rows) = &dream else {
        panic!("counters errors result is not a tuple: {dream:?}");
    };
    assert_eq!(rows.len(), 9);
    let expected = [
        ("new", "badarg"),
        ("new", "badarg"),
        ("new", "system_limit"),
        ("get", "badarg"),
        ("add", "badarg"),
        ("sub", "badarith"),
        ("sub", "badarg"),
        ("put", "badarg"),
        ("info", "badarg"),
    ];
    for (row, (function, reason)) in rows.iter().zip(expected) {
        let EtfTerm::Tuple(caught) = row else {
            panic!("caught counters error is not a tuple: {row:?}");
        };
        assert_eq!(caught[0], atom("error"));
        assert_eq!(caught[1], atom(reason));
        let EtfTerm::Tuple(frame) = &caught[2] else {
            panic!("caught counters error lacks a frame: {:?}", caught[2]);
        };
        assert_eq!(frame[0], atom("counters"));
        assert_eq!(frame[1], atom(function));
        let EtfTerm::List { elements, tail } = &frame[3] else {
            panic!("caught counters error lacks frame metadata: {:?}", frame[3]);
        };
        assert_eq!(tail.as_ref(), &EtfTerm::Nil);
        assert_eq!(elements.len(), 1);
    }
}

#[test]
fn selected_etf_recipe_recovers_only_while_exact_allocation_is_live() {
    let mut scenario = CrossScenario::new();
    let observer = scenario.spawn(CALLER_HOME, "await_one", vec![], SpawnOpts::default());
    scenario.drive_until_status(CALLER_HOME, &observer, ProcessStatus::Waiting);
    let holder = scenario.spawn(
        TARGET_HOME,
        "export_counter",
        vec![EtfTerm::Pid(observer.to_erly())],
        SpawnOpts::default(),
    );
    let exported = scenario.drive_until_exits(std::slice::from_ref(&observer));
    let reference = exit_value(&exported, &observer).clone();
    let EtfTerm::Tuple(fields) = &reference else {
        panic!("the selected counters value must retain its tagged tuple shell");
    };
    assert!(matches!(
        fields.as_slice(),
        [EtfTerm::Atom(_), EtfTerm::Reference(_)]
    ));
    assert_eq!(
        scenario.schedulers[TARGET_HOME]
            .test_with_resident(&holder, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
        "the source allocation remains live while the ETF identity is recovered",
    );

    let recovered = scenario.spawn(
        CALLER_HOME,
        "read_counter",
        vec![reference.clone()],
        SpawnOpts::default(),
    );
    let recovered_exit = scenario.drive_until_exits(std::slice::from_ref(&recovered));
    assert_eq!(
        exit_value(&recovered_exit, &recovered),
        &EtfTerm::SmallInteger(73),
        "the selected inbound recipe recovers the exact live counters payload",
    );

    let releaser = scenario.spawn(
        CALLER_HOME,
        "release_counter",
        vec![EtfTerm::Pid(holder.to_erly())],
        SpawnOpts::default(),
    );
    let released = scenario.drive_until_exits(&[releaser.clone(), holder.clone()]);
    assert_eq!(exit_value(&released, &releaser), &atom("released"));
    assert_eq!(exit_value(&released, &holder), &EtfTerm::SmallInteger(73));

    let expired = scenario.spawn(
        CALLER_HOME,
        "read_counter",
        vec![reference],
        SpawnOpts::default(),
    );
    let expired_exit = scenario.drive_until_exits(std::slice::from_ref(&expired));
    assert_eq!(
        exit_value(&expired_exit, &expired),
        &atom("badarg"),
        "an expired recovery association decodes as an ordinary reference",
    );
}

#[test]
fn magic_ref_crosses_owner_and_survives_major_gc_before_exact_mutation() {
    let mut scenario = CrossScenario::new();
    let observer = scenario.spawn(CALLER_HOME, "await_one", vec![], SpawnOpts::default());
    scenario.drive_until_status(CALLER_HOME, &observer, ProcessStatus::Waiting);
    let receiver = scenario.spawn(
        TARGET_HOME,
        "cross_receiver",
        vec![EtfTerm::Pid(observer.to_erly())],
        SpawnOpts::default(),
    );
    scenario.drive_until_status(TARGET_HOME, &receiver, ProcessStatus::Waiting);
    let sender = scenario.spawn(
        CALLER_HOME,
        "cross_sender",
        vec![EtfTerm::Pid(receiver.to_erly())],
        SpawnOpts::default(),
    );
    let held = scenario.drive_until_exits(&[sender.clone(), observer.clone()]);
    assert_eq!(exit_value(&held, &sender), &atom("sent"));
    assert_eq!(
        exit_value(&held, &observer),
        &EtfTerm::Tuple(vec![atom("held"), EtfTerm::Pid(receiver.to_erly()),]),
        "the target acknowledges only after retaining the MagicRef across its inner receive",
    );
    assert_eq!(
        scenario.schedulers[TARGET_HOME]
            .test_with_resident(&receiver, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
    );

    let collections_before = scenario.schedulers[CALLER_HOME]
        .vm_registries()
        .gc_accounting
        .totals()
        .0;
    let collector = scenario.spawn(
        CALLER_HOME,
        "gc_requester",
        vec![EtfTerm::Pid(receiver.to_erly())],
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            min_heap_size: Some(100_000),
            ..SpawnOpts::default()
        },
    );
    let collected = scenario.drive_until_exits(std::slice::from_ref(&collector));
    assert_eq!(exit_value(&collected, &collector), &atom("ok"));
    assert!(
        scenario.schedulers[CALLER_HOME]
            .vm_registries()
            .gc_accounting
            .totals()
            .0
            > collections_before,
        "the real system-task reply follows one completed major collection",
    );
    assert_eq!(
        scenario.schedulers[TARGET_HOME]
            .test_with_resident(&receiver, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
        "system-task service preserves the receive-parked process and its MagicRef root",
    );

    let continuer = scenario.spawn(
        CALLER_HOME,
        "send_continue",
        vec![EtfTerm::Pid(receiver.to_erly())],
        SpawnOpts::default(),
    );
    let completed = scenario.drive_until_exits(&[continuer.clone(), receiver.clone()]);
    assert_eq!(exit_value(&completed, &continuer), &atom("continued"));
    let EtfTerm::Tuple(fields) = exit_value(&completed, &receiver) else {
        panic!("cross-home counters result is not a tuple");
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], EtfTerm::SmallInteger(42));
    assert_eq!(fields[1], EtfTerm::SmallInteger(40));
    let EtfTerm::Map(info) = &fields[2] else {
        panic!(
            "cross-home counters info result is not a map: {:?}",
            fields[2]
        );
    };
    assert_eq!(
        info.len(),
        2,
        "write_concurrency info has only memory and size"
    );
    assert_eq!(
        info.iter()
            .find_map(|(key, value)| (key == &atom("size")).then_some(value)),
        Some(&EtfTerm::SmallInteger(1)),
    );
    assert!(
        info.iter()
            .find_map(|(key, value)| (key == &atom("memory")).then_some(value))
            .and_then(erly_etf::term_to_i64)
            .is_some_and(|memory| memory >= 0),
    );
}
