//! Real-BEAM differential for the complete ETF BIF family and counters
//! MagicRef identity.
//!
//! The committed fixture exercises every `term_to_binary/1,2` and
//! `binary_to_term/1,2` call shape against the pinned OTP. The selected
//! composition additionally proves that the resident continuation yields,
//! permits same-home progress, and preserves one live counters allocation
//! across physical scheduler owners.

use std::process::Command;
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::HashMap;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Mutex;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_code_server::ActivatedExecutionModule;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::BifVisibility;
use dreamvm_ir::{DreamModule, Instruction, lower};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::ProcessStatus;
use dreamvm_process::SpawnOpts;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::EntryPoint;
use dreamvm_sched::Scheduler;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RunResult, SchedulerExitReason, SchedulerSet};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BifResolver, Pid as DreamPid, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "counters_magic_ref_etf";
#[cfg(feature = "term-heap-kernel-migration")]
const DRIVE_BUDGET: usize = 500_000;
#[cfg(feature = "term-heap-kernel-migration")]
const LARGE_TERM_COUNT: usize = 16_384;
#[cfg(feature = "term-heap-kernel-migration")]
const CALLER_HOME: usize = 0;
#[cfg(feature = "term-heap-kernel-migration")]
const TARGET_HOME: usize = 1;

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atom"))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn unexpected_fixture_bif<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("the fixture-only selected terminal installs")
}

fn fixture_bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        for (function, arity) in [
            ("term_to_binary", 1),
            ("term_to_binary", 2),
            ("binary_to_term", 1),
            ("binary_to_term", 2),
        ] {
            let module = Atom::known("erlang");
            let function_atom = Atom::from_utf8(function.as_bytes()).unwrap();
            assert!(
                table.resolve_bif(&module, &function_atom, arity).is_some(),
                "the selected lexical BIF table must own erlang:{function}/{arity}",
            );
            assert!(
                table
                    .resolve_process_bif_index(&module, &function_atom, arity)
                    .is_none(),
                "erlang:{function}/{arity} must not enter the process-BIF registry",
            );
        }

        // Scheduler construction also lowers embedded support modules. Every
        // canonical row absent from both production registries fails closed;
        // the four ETF rows above always resolve to their production owners.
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
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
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
        .expect("parse counters MagicRef ETF fixture");
    lower(&repr, bifs).expect("lower counters MagicRef ETF fixture")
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

fn assert_external_call_shape(
    module: &DreamModule,
    wrapper: &str,
    target: &str,
    arity: u32,
    tail: bool,
) {
    let sites = function_instructions(module, wrapper, arity)
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::CallExt { dest, .. } if !tail => Some(dest),
            Instruction::CallExtOnly { dest, .. } if tail => Some(dest),
            _ => None,
        })
        .filter(|dest| {
            module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == target)
                && dest.arity == arity
                && {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        dest.bif_ref().is_some() && dest.process_bif_index().is_none()
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        dest.bif_ref().is_some() || dest.process_bif_index().is_some()
                    }
                }
        })
        .count();
    assert_eq!(
        sites,
        1,
        "{wrapper}/{arity} has one resolved {} erlang:{target}/{arity} site",
        if tail { "CallExtOnly" } else { "CallExt" },
    );
}

fn assert_all_call_shapes(module: &DreamModule) {
    for (wrapper, target, arity, tail) in [
        ("encode1_call", "term_to_binary", 1, false),
        ("encode1_tail", "term_to_binary", 1, true),
        ("encode2_call", "term_to_binary", 2, false),
        ("encode2_tail", "term_to_binary", 2, true),
        ("decode1_call", "binary_to_term", 1, false),
        ("decode1_tail", "binary_to_term", 1, true),
        ("decode2_call", "binary_to_term", 2, false),
        ("decode2_tail", "binary_to_term", 2, true),
    ] {
        assert_external_call_shape(module, wrapper, target, arity, tail);
    }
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
        .expect("run pinned OTP ETF oracle");
    assert!(
        output.status.success(),
        "OTP ETF oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    Some(
        erly_etf::decode_with_prefix(&output.stdout).expect("pinned OTP ETF oracle emits one term"),
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_dream(function: &str) -> EtfTerm {
    let bifs = fixture_bif_table();
    let module = lower_fixture(&bifs);
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate counters MagicRef ETF fixture");
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern ETF fixture entry");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let result = scheduler
        .run_entry(&pid)
        .expect("the counters MagicRef ETF fixture must complete");
    dreamvm_etf::dream_to_etf(&result).expect("the ETF fixture result is portable")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_expired_dream(backend: &str) -> EtfTerm {
    let bifs = fixture_bif_table();
    let module = lower_fixture(&bifs);
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate counters MagicRef ETF fixture");
    let encode = scheduler
        .atom_table()
        .intern("encode_and_release")
        .expect("intern expired encoder");
    let options = EtfTerm::List {
        elements: vec![atom(backend)],
        tail: Box::new(EtfTerm::Nil),
    };
    let options = dreamvm_etf::etf_to_dream(&options, scheduler.atom_table())
        .expect("convert counters options");
    let encoder = scheduler.spawn_activated_module(
        Arc::clone(&module),
        EntryPoint {
            function: encode,
            args: vec![options],
        },
        SpawnOpts::default(),
    );
    let encoded = scheduler
        .run_entry(&encoder)
        .expect("expired encoder completes before decode");
    let decode = scheduler
        .atom_table()
        .intern("decode_expired")
        .expect("intern expired decoder");
    let decoder = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function: decode,
            args: vec![encoded],
        },
        SpawnOpts::default(),
    );
    let result = scheduler
        .run_entry(&decoder)
        .expect("expired decoder completes");
    dreamvm_etf::dream_to_etf(&result).expect("expired decoder result is portable")
}

#[cfg(feature = "term-heap-kernel-migration")]
struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scenario {
    fn new() -> Self {
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate selected ETF fixture");
        Self { scheduler, module }
    }

    fn spawn(&mut self, function: &str, args: &[EtfTerm]) -> DreamPid {
        let function = self
            .scheduler
            .atom_table()
            .intern(function)
            .expect("intern selected ETF fixture function");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare selected ETF fixture arguments");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.module), entry, SpawnOpts::default())
    }

    fn drive_until_exit(&mut self, pid: &DreamPid) -> EtfTerm {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(exited, reason, value) if &exited == pid => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    return dreamvm_etf::owned_to_etf(value)
                        .expect("selected ETF result projects to ETF");
                }
                RunResult::Exception(
                    exited,
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                ) if &exited == pid => {
                    let (class, _, reason, stack) = exception.into_parts();
                    panic!(
                        "selected ETF fixture raised {class:?}: reason={:?} stack={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stack),
                    )
                }
                RunResult::Exception(exited, error) if &exited == pid => {
                    panic!("selected ETF fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected ETF fixture")
                }
                _ => {}
            }
        }
        panic!("selected ETF fixture exceeded its scheduler budget")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_dream(function: &str) -> EtfTerm {
    let mut scenario = Scenario::new();
    let pid = scenario.spawn(function, &[]);
    scenario.drive_until_exit(&pid)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_expired_dream(backend: &str) -> EtfTerm {
    let mut scenario = Scenario::new();
    let options = EtfTerm::List {
        elements: vec![atom(backend)],
        tail: Box::new(EtfTerm::Nil),
    };
    let encoder = scenario.spawn("encode_and_release", &[options]);
    let encoded = scenario.drive_until_exit(&encoder);
    let decoder = scenario.spawn("decode_expired", &[encoded]);
    scenario.drive_until_exit(&decoder)
}

#[test]
fn complete_etf_family_call_shapes_resolve_to_production_bifs() {
    let bifs = fixture_bif_table();
    let module = lower_fixture(&bifs);
    assert_all_call_shapes(&module);
}

#[test]
fn complete_etf_family_matches_pinned_otp() {
    let dream = run_dream("run");
    let EtfTerm::Tuple(rows) = &dream else {
        panic!("ETF fixture result is not a tuple: {dream:?}");
    };
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0],
        EtfTerm::Tuple(vec![atom("true"), EtfTerm::SmallInteger(42)])
    );
    assert_eq!(rows[1], rows[0]);
    assert_eq!(rows[2], EtfTerm::Tuple(vec![atom("true"), atom("true")]));
    let Some(otp) = run_pinned_otp("run") else {
        eprintln!("pinned OTP unavailable; complete ETF differential excluded precisely");
        return;
    };
    assert_eq!(dream, otp);
}

#[test]
fn expired_magic_refs_fall_back_to_ordinary_references() {
    for (backend, otp_function) in [
        ("atomics", "expired_atomics"),
        ("write_concurrency", "expired_write_concurrency"),
    ] {
        let dream = run_expired_dream(backend);
        assert_eq!(dream, atom("badarg"));
        let Some(otp) = run_pinned_otp(otp_function) else {
            eprintln!("pinned OTP unavailable; expired MagicRef differential excluded precisely");
            continue;
        };
        assert_eq!(dream, otp, "expired {backend} reference matches pinned OTP");
    }
}

#[test]
fn etf_options_match_pinned_otp_exactly() {
    let dream = run_dream("options");
    let Some(otp) = run_pinned_otp("options") else {
        eprintln!("pinned OTP unavailable; ETF options differential excluded precisely");
        return;
    };
    assert_eq!(dream, otp, "options/0 must match pinned OTP exactly");
}

#[test]
fn etf_normalized_errors_match_pinned_otp_exactly() {
    let dream = run_dream("errors");
    let Some(otp) = run_pinned_otp("errors") else {
        eprintln!("pinned OTP unavailable; ETF error differential excluded precisely");
        return;
    };
    assert_eq!(dream, otp, "errors/0 must match pinned OTP exactly");
}

#[cfg(feature = "term-heap-kernel-migration")]
type LocalPidKey = (u32, u32);
#[cfg(feature = "term-heap-kernel-migration")]
type Placement = Arc<Mutex<HashMap<LocalPidKey, usize>>>;

#[cfg(feature = "term-heap-kernel-migration")]
fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the ETF placement table contains only local pids")
}

#[cfg(feature = "term-heap-kernel-migration")]
struct CrossScenario {
    schedulers: Vec<Scheduler>,
    placement: Placement,
    module: Arc<ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CrossScenario {
    fn new() -> Self {
        let bifs = fixture_bif_table();
        let module = lower_fixture(&bifs);
        let mut primary = Scheduler::new(AtomTable::default(), bifs);
        let module = primary
            .activate_portable_module(Arc::new(module))
            .expect("activate cross-owner ETF fixture");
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

    fn spawn(&mut self, home: usize, function: &str, args: &[EtfTerm]) -> DreamPid {
        let function = self.schedulers[home]
            .atom_table()
            .intern(function)
            .expect("intern cross-owner ETF fixture function");
        let entry = self.schedulers[home]
            .prepare_selected_direct_entry(function, args)
            .expect("prepare cross-owner ETF fixture arguments");
        let pid = self.schedulers[home].spawn_activated_module(
            Arc::clone(&self.module),
            entry,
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
                    panic!("ETF fixture raised before {wanted:?}: {error:?}")
                }
                RunResult::Exited(exited, reason, _) if &exited == pid => {
                    panic!("ETF fixture exited before {wanted:?}: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while waiting for ETF fixture")
                }
                _ => {}
            }
        }
        panic!("ETF fixture did not reach {wanted:?}")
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
                                    .expect("cross-owner ETF result projects to ETF"),
                            ));
                        }
                    }
                    RunResult::Exception(pid, error)
                        if awaited.iter().any(|awaited| awaited == &pid) =>
                    {
                        panic!("cross-owner ETF fixture raised: {error:?}")
                    }
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("node terminated while driving cross-owner ETF fixture")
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
        panic!("cross-owner ETF fixtures did not exit")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn exit_value<'a>(exits: &'a [(DreamPid, EtfTerm)], pid: &DreamPid) -> &'a EtfTerm {
    &exits
        .iter()
        .find(|(exited, _)| exited == pid)
        .unwrap_or_else(|| panic!("missing ETF fixture exit for {pid:?}"))
        .1
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_etf_preserves_live_magic_ref_across_physical_owners() {
    for backend in ["atomics", "write_concurrency"] {
        let mut scenario = CrossScenario::new();
        let observer = scenario.spawn(CALLER_HOME, "wait", &[]);
        scenario.drive_until_status(CALLER_HOME, &observer, ProcessStatus::Waiting);
        let decoder = scenario.spawn(
            TARGET_HOME,
            "cross_decoder",
            &[EtfTerm::Pid(observer.to_erly())],
        );
        scenario.drive_until_status(TARGET_HOME, &decoder, ProcessStatus::Waiting);
        let encoder = scenario.spawn(
            CALLER_HOME,
            "cross_encoder",
            &[EtfTerm::Pid(decoder.to_erly()), atom(backend)],
        );
        let exits =
            scenario.drive_until_exits(&[encoder.clone(), decoder.clone(), observer.clone()]);
        assert_eq!(
            exit_value(&exits, &encoder),
            &EtfTerm::Tuple(vec![
                atom(backend),
                EtfTerm::SmallInteger(42),
                EtfTerm::SmallInteger(42),
            ]),
        );
        assert_eq!(exit_value(&exits, &decoder), &atom("decoded"));
        assert_eq!(
            exit_value(&exits, &observer),
            &EtfTerm::Tuple(vec![atom("decoded"), EtfTerm::Pid(decoder.to_erly())]),
        );
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_large_codec_interleaves(
    function: &str,
    args: Vec<EtfTerm>,
    expected_tag: &str,
) -> EtfTerm {
    let mut scenario = Scenario::new();
    let observer = scenario.spawn("wait", &[]);
    let worker_args = std::iter::once(EtfTerm::Pid(observer.to_erly()))
        .chain(args)
        .collect::<Vec<_>>();
    let worker = scenario.spawn(function, &worker_args);
    let mut marker = None;
    let mut started = false;
    let mut holder_observed = false;
    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, reason, _) if pid == worker => {
                panic!("large {function} completed before interleaving marker: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == worker => {
                panic!("large {function} raised before interleaving marker: {error:?}")
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == observer => {
                let started_value = dreamvm_etf::owned_to_etf(value)
                    .expect("large-codec start marker projects to ETF");
                let EtfTerm::Tuple(fields) = &started_value else {
                    panic!("large-codec start marker is not a tuple: {started_value:?}");
                };
                assert_eq!(fields[0], atom("started"));
                assert_eq!(fields[1], EtfTerm::Pid(worker.to_erly()));
                started = true;
            }
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == worker && started => {
                let live = scenario.scheduler.test_has_resident_yielding_bif(&worker);
                holder_observed |= live;
                if live && marker.is_none() {
                    marker = Some(scenario.spawn("marker", &[]));
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value)
                if marker.as_ref().is_some_and(|marker| marker == &pid) =>
            {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("marker result projects to ETF"),
                    atom("marker"),
                );
                let result = scenario.drive_until_exit(&worker);
                let EtfTerm::Tuple(fields) = &result else {
                    panic!("large {function} result is not a tuple: {result:?}");
                };
                assert_eq!(fields[0], atom(expected_tag));
                assert!(
                    holder_observed,
                    "the real ETF holder yielded before completion"
                );
                return result;
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while proving ETF interleaving")
            }
            _ => {}
        }
    }
    panic!("large {function} did not interleave with a same-home marker")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn large_etf_term() -> EtfTerm {
    EtfTerm::List {
        elements: (0..LARGE_TERM_COUNT)
            .map(|value| match value {
                0..=255 => EtfTerm::SmallInteger(value as u8),
                _ => EtfTerm::Integer(value as i32),
            })
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_large_encode_and_decode_interleave_across_yields() {
    let large = large_etf_term();
    let encoded = assert_large_codec_interleaves("large_encode", vec![large.clone()], "encoded");
    let EtfTerm::Tuple(encoded_fields) = &encoded else {
        unreachable!();
    };
    assert!(
        matches!(&encoded_fields[1], EtfTerm::Binary(bytes) if !bytes.is_empty()),
        "large encode reports a nonempty binary",
    );

    let binary = EtfTerm::Binary(erly_etf::encode_with_prefix(&large));
    let decoded = assert_large_codec_interleaves("large_decode", vec![binary], "decoded");
    assert_eq!(decoded, EtfTerm::Tuple(vec![atom("decoded"), large]));
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_large_codec_survives_major_gc(
    function: &str,
    args: Vec<EtfTerm>,
    expected_tag: &str,
) -> EtfTerm {
    let mut scenario = Scenario::new();
    let observer = scenario.spawn("wait", &[]);
    let worker_args = std::iter::once(EtfTerm::Pid(observer.to_erly()))
        .chain(args)
        .collect::<Vec<_>>();
    let worker = scenario.spawn(function, &worker_args);
    let collections_before = scenario.scheduler.vm_registries().gc_accounting.totals().0;
    let mut started = false;
    let mut holder_observed = false;
    let mut requested = false;
    let mut requester = None;
    let mut requester_exited = false;
    let mut worker_result = None;

    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == observer => {
                let value = dreamvm_etf::owned_to_etf(value)
                    .expect("large-codec start marker projects to ETF");
                let EtfTerm::Tuple(fields) = &value else {
                    panic!("large-codec start marker is not a tuple: {value:?}");
                };
                assert_eq!(fields[0], atom("started"));
                assert_eq!(fields[1], EtfTerm::Pid(worker.to_erly()));
                started = true;
            }
            RunResult::Waiting(pid) | RunResult::Yielded(pid) if pid == worker && started => {
                let live = scenario.scheduler.test_has_resident_yielding_bif(&worker);
                holder_observed |= live;
                if live && !requested {
                    requester =
                        Some(scenario.spawn("gc_requester", &[EtfTerm::Pid(worker.to_erly())]));
                    requested = true;
                }
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, _)
                if requester
                    .as_ref()
                    .is_some_and(|requester| requester == &pid) =>
            {
                requester_exited = true;
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == worker => {
                assert!(requested, "major GC is requested before codec completion");
                worker_result = Some(
                    dreamvm_etf::owned_to_etf(value)
                        .expect("post-GC selected ETF result projects to ETF"),
                );
            }
            RunResult::Exited(pid, reason, _)
                if pid == worker
                    || requester
                        .as_ref()
                        .is_some_and(|requester| requester == &pid) =>
            {
                panic!("large ETF GC participant exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error)
                if pid == worker
                    || requester
                        .as_ref()
                        .is_some_and(|requester| requester == &pid) =>
            {
                panic!("large ETF GC participant raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while forcing selected ETF collection")
            }
            _ => {}
        }
        if requester_exited && worker_result.is_some() {
            break;
        }
    }

    assert!(
        holder_observed,
        "the real ETF holder is live before collection"
    );
    assert!(requested, "the large codec yields before completion");
    assert!(requester_exited, "the requested major collection replies");
    assert!(
        scenario.scheduler.vm_registries().gc_accounting.totals().0 > collections_before,
        "the requested major collection runs while codec state is retained",
    );
    let result = worker_result.expect("the post-GC codec operation completes");
    let EtfTerm::Tuple(fields) = &result else {
        panic!("large {function} result is not a tuple: {result:?}");
    };
    assert_eq!(fields[0], atom(expected_tag));
    result
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_large_encode_and_decode_survive_major_gc() {
    let large = large_etf_term();
    let encoded =
        assert_large_codec_survives_major_gc("large_encode", vec![large.clone()], "encoded");
    let EtfTerm::Tuple(encoded_fields) = &encoded else {
        unreachable!();
    };
    assert!(
        matches!(&encoded_fields[1], EtfTerm::Binary(bytes) if !bytes.is_empty()),
        "post-GC large encode reports a nonempty binary",
    );

    let binary = EtfTerm::Binary(erly_etf::encode_with_prefix(&large));
    let decoded = assert_large_codec_survives_major_gc("large_decode", vec![binary], "decoded");
    assert_eq!(decoded, EtfTerm::Tuple(vec![atom("decoded"), large]));
}
