//! Real-BEAM oracle for selected cross-scheduler `process_info/2` transport.
//!
//! Every process in these tests executes the pinned-OTP fixture. Rust fixes
//! the two scheduler homes and controls which owner runs next, but it does not
//! construct an interpreter program or publish a process signal directly.
//! This makes the target request, the requester's trap, ordinary suffixes, and
//! terminal exits travel through the production BEAM BIF and ingress paths.
//!
//! OTP 29.0.5 authorities:
//!
//! - `erl_bif_info.c:1658-1687` reports `waiting` while a receive-parked
//!   process only runs to serve its process-info signal;
//! - `erl_proc_sig_queue.c:5316-5433` serves exactly the accepted request and
//!   routes its reply to the caller;
//! - `erl_proc_sig_queue.c:6292-6342` preserves same-sender signal order, so
//!   request then kill observes the target and kill then request does not.

#![cfg(feature = "term-heap-kernel-migration")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ProcessExecutionRootKind, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{
    OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid, Term, VmIdentityDomain,
};
use erly_symbols::Atom;

const CALLER_HOME: usize = 0;
const TARGET_HOME: usize = 1;
const DRIVE_BUDGET: usize = 4_000;

type LocalPidKey = (u32, u32);
type Placement = Arc<Mutex<HashMap<LocalPidKey, usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the deterministic placement table only contains local pids")
}

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("fixture atoms are ASCII"))
}

fn atom_list(names: &[&str]) -> Term {
    names
        .iter()
        .rev()
        .fold(Term::nil(), |tail, name| Term::cons(atom(name), tail))
}

fn lower_fixture(atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_info_selected_transport",
    ))
    .expect("parse process_info_selected_transport.beam");
    lower(&repr, bifs).expect("lower process-info transport fixture")
}

struct Scenario {
    schedulers: Vec<Scheduler>,
    placement: Placement,
    module: Arc<ActivatedExecutionModule>,
}

impl Scenario {
    fn new() -> Self {
        let atoms = AtomTable::default();
        let bifs = BifTable::new();
        let module = lower_fixture(&atoms, &bifs);
        let mut primary = Scheduler::new(atoms, bifs);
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

    fn spawn_fixture(&mut self, home: usize, function: &str, args: Vec<Term>) -> DreamPid {
        let function = self.schedulers[home]
            .atom_table()
            .intern(function)
            .expect("intern fixture function");
        let pid = self.schedulers[home].spawn_activated_module(
            Arc::clone(&self.module),
            EntryPoint { function, args },
            SpawnOpts::default(),
        );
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
            vec![Term::pid(ready_observer.clone())],
        );
        self.drive_until_status(TARGET_HOME, &target, ProcessStatus::Waiting);
        let exits = self.drive_until_exits(&[ready_observer.clone()]);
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
            vec![Term::pid(ready_observer.clone())],
        );
        self.drive_until_status(TARGET_HOME, &target, ProcessStatus::Hibernated);
        let exits = self.drive_until_exits(&[ready_observer.clone()]);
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
            vec![Term::pid(ready_observer.clone())],
        );
        self.drive_until_status(TARGET_HOME, &target, ProcessStatus::Waiting);
        let exits = self.drive_until_exits(&[ready_observer.clone()]);
        assert_eq!(
            exits.value(&ready_observer),
            &Value::tuple(vec![
                Value::atom("sensitive_ready"),
                Value::Pid(target.clone()),
            ])
        );
        target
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
            OwnedTermVisitEvent::BeginTuple { arity } => Token::BeginTuple(arity),
            OwnedTermVisitEvent::BeginCons => Token::BeginCons,
            OwnedTermVisitEvent::BeginMap { pair_count } => Token::BeginMap(pair_count),
            OwnedTermVisitEvent::End => Token::End,
            OwnedTermVisitEvent::Float(_)
            | OwnedTermVisitEvent::BigInt { .. }
            | OwnedTermVisitEvent::Reference(_)
            | OwnedTermVisitEvent::Port(_)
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

fn envelope_fields<'a>(value: &'a Value, tag: &str, arity: usize) -> &'a [Value] {
    let Value::Tuple(fields) = value else {
        panic!("expected {tag} envelope, found {value:?}");
    };
    assert_eq!(fields.len(), arity, "{tag} envelope arity");
    assert_eq!(fields[0], Value::atom(tag), "{tag} envelope tag");
    fields
}

fn info_items() -> Term {
    atom_list(&["status", "messages", "message_queue_len"])
}

fn run_probe(scenario: &mut Scenario, target: &DreamPid, items: Term) -> Value {
    let observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            Term::pid(observer.clone()),
            Term::pid(target.clone()),
            items,
        ],
    );
    scenario.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);
    let exits = scenario.drive_until_exits(&[requester.clone(), observer.clone()]);
    assert_eq!(exits.value(&requester), exits.value(&observer));
    exits.value(&requester).clone()
}

#[test]
fn self_status_is_running_in_singleton_and_list_forms() {
    let mut scenario = Scenario::new();
    let observer = scenario.spawn_observer();
    let requester = scenario.spawn_fixture(
        CALLER_HOME,
        "self_status",
        vec![Term::pid(observer.clone())],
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
            Term::pid(reply_observer.clone()),
            Term::pid(target.clone()),
            info_items(),
        ],
    );
    scenario.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);

    let marker_observer = scenario.spawn_observer();
    let marker = atom("after_request_cutoff");
    let marker_sender = scenario.spawn_fixture(
        CALLER_HOME,
        "marker",
        vec![
            Term::pid(marker_observer.clone()),
            Term::pid(target.clone()),
            marker,
        ],
    );
    let marker_sent = scenario.drive_until_exits(&[marker_sender.clone()]);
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
            Term::pid(observer.clone()),
            Term::pid(target.clone()),
            info_items(),
            atom("before_reply"),
        ],
    );
    scenario.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);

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
            Term::pid(observer.clone()),
            Term::pid(target.clone()),
            info_items(),
        ],
    );
    request_first.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);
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
            Term::pid(observer.clone()),
            Term::pid(target.clone()),
            info_items(),
        ],
    );
    kill_first.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);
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
        vec![Term::pid(kill_observer.clone()), Term::pid(target.clone())],
    );
    dead_target.drive_until_exits(&[killer, kill_observer]);
    dead_target.drive_until_absent(TARGET_HOME, &target);

    let reply_observer = dead_target.spawn_observer();
    let requester = dead_target.spawn_fixture(
        CALLER_HOME,
        "probe",
        vec![
            Term::pid(reply_observer.clone()),
            Term::pid(target.clone()),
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
            Term::pid(abandoned_reply.clone()),
            Term::pid(target.clone()),
            info_items(),
        ],
    );
    dead_requester.drive_until_status(CALLER_HOME, &requester, ProcessStatus::TrapWaiting);

    let kill_observer = dead_requester.spawn_observer();
    let killer = dead_requester.spawn_fixture(
        CALLER_HOME,
        "killer",
        vec![
            Term::pid(kill_observer.clone()),
            Term::pid(requester.clone()),
        ],
    );
    dead_requester.drive_until_exits(&[killer, kill_observer]);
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
        Some(ProcessStatus::Hibernated),
        "introspection does not dispatch a hibernated target's resume MFA"
    );

    let mut suspended = Scenario::new();
    let target = suspended.spawn_target();
    let observer = suspended.spawn_observer();
    let requester = suspended.spawn_fixture(
        CALLER_HOME,
        "suspend_then_probe",
        vec![
            Term::pid(observer.clone()),
            Term::pid(target.clone()),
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
    assert_eq!(
        suspended.schedulers[TARGET_HOME]
            .test_with_resident(&target, |process| process.status.clone()),
        Some(ProcessStatus::Suspended),
        "introspection does not resume a suspended target"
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
