//! Pinned-OTP and real-BEAM oracle for `prim_file:list_dir/1` warning policy.
//!
//! The fixture runs the actual BIF through both call forms over Unix filenames
//! which are not valid UTF-8. The mode oracle normalizes only VM-local pids and
//! wall-clock time. Selected-only scheduler tests below keep the raw message
//! order so they can prove warning settlement precedes the caller continuation.

#![cfg(unix)]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use std::sync::mpsc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::BifCostMetadata;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::BifVisibility;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use dreamvm_process::{ExitReason, ProcessStatus};
use dreamvm_resources::vm_settings::{FilenameWarningMode, NativeNameEncoding};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::EntryPoint;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BifResolver, Pid as DreamPid};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "prim_file_list_dir_warning";
const DRIVE_BUDGET: usize = 100_000;
static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atom is UTF-8"))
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
    // Naming this selected export also anchors the crate's lexical inventory.
    let _encoding_anchor = dreamvm_bif_file::NativeNameEncoding::Utf8;
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    table.extend_entries(dreamvm_bif_file::BIF_REGISTRY.iter().map(|entry| {
        dreamvm_error::BifRegistration::manual(
            entry.module,
            entry.function,
            entry.arity,
            entry.cost,
            entry.func as dreamvm_bif_erlang::BifFn,
            BifCostMetadata::legacy(),
            "dreamvm-bif-file",
            "dreamvm_bif_file::dispatch::BIF_REGISTRY",
        )
    }));

    // Scheduler construction lowers embedded support modules too. Any
    // canonical erlang row absent from both real providers gets a closed test
    // stub. The fixture's file and process operations remain production rows.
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
        .expect("parse prim_file list_dir warning fixture");
    lower(&repr, bifs).expect("lower prim_file list_dir warning fixture")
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

fn assert_list_dir_call_shape(module: &DreamModule, wrapper: &str, arity: u32, tail: bool) {
    let count = function_instructions(module, wrapper, arity)
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::CallExt { dest, .. } if !tail => Some(dest),
            Instruction::CallExtOnly { dest, .. } if tail => Some(dest),
            _ => None,
        })
        .filter(|dest| {
            module
                .atom(dest.module)
                .is_some_and(|value| value.as_str() == "prim_file")
                && module
                    .atom(dest.function)
                    .is_some_and(|value| value.as_str() == "list_dir")
                && dest.arity == 1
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
        "{wrapper}/{arity} has one production prim_file:list_dir/1 {} site: {:?}",
        if tail { "CallExtOnly" } else { "CallExt" },
        function_instructions(module, wrapper, arity),
    );
}

struct StagedDir(PathBuf);

impl StagedDir {
    fn new() -> Self {
        Self::with_names(&[
            b"valid_a".as_slice(),
            b"bad_a_\xff".as_slice(),
            b"valid_b".as_slice(),
            b"bad_b_\xfe".as_slice(),
        ])
    }

    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    fn single_warning() -> Self {
        Self::with_names(&[b"valid_a".as_slice(), b"bad_a_\xff".as_slice()])
    }

    fn with_names(names: &[&[u8]]) -> Self {
        let serial = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "dreamvm-list-dir-warning-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create warning-oracle directory");
        for &raw in names {
            let name = OsStr::from_bytes(raw);
            fs::write(path.join(name), b"fixture")
                .unwrap_or_else(|error| panic!("stage raw filename {raw:?}: {error}"));
        }
        Self(path)
    }

    fn etf_path(&self) -> EtfTerm {
        EtfTerm::List {
            elements: self
                .0
                .as_os_str()
                .as_bytes()
                .iter()
                .copied()
                .map(EtfTerm::SmallInteger)
                .collect(),
            tail: Box::new(EtfTerm::Nil),
        }
    }
}

impl Drop for StagedDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn otp_mode_flag(mode: &str) -> &'static str {
    match mode {
        "warning" => "+fnuw",
        "ignore" => "+fnui",
        "error" => "+fnue",
        _ => panic!("unknown filename warning mode {mode}"),
    }
}

fn warning_mode(mode: &str) -> FilenameWarningMode {
    match mode {
        "warning" => FilenameWarningMode::Warning,
        "ignore" => FilenameWarningMode::Ignore,
        "error" => FilenameWarningMode::Error,
        _ => panic!("unknown filename warning mode {mode}"),
    }
}

fn run_pinned_otp_mode(dir: &Path, mode: &str) -> (EtfTerm, EtfTerm) {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the mise-pinned OTP installation is required");
    let erl = otp.executable("erl").expect("resolve pinned erl");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let dir = dir
        .to_str()
        .expect("the staging parent path is UTF-8 and contains no escapes");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), case whereis(logger) of undefined->ok;_->unregister(logger) end, true=register(logger,self()), {{ok,Before}}=prim_file:list_dir_all(\"{dir}\"), Result={FIXTURE}:mode_snapshot(\"{dir}\",{mode},Before), ok=file:write_file(\"/dev/stdout\",term_to_binary({{Before,Result}})), halt().",
        fixture.display(),
    );
    let output = Command::new(erl)
        .arg(otp_mode_flag(mode))
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP prim_file warning oracle");
    assert!(
        output.status.success(),
        "pinned OTP {mode} oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let value =
        erly_etf::decode_with_prefix(&output.stdout).expect("pinned OTP emits one ETF term");
    let EtfTerm::Tuple(fields) = &value else {
        panic!("pinned OTP emits list_dir_all and normalized result")
    };
    assert_eq!(fields.len(), 2);
    (fields[0].clone(), fields[1].clone())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Scenario {
    fn new(mode: &str) -> Self {
        let table = fixture_bif_table();
        let module = lower_fixture(&table);
        let mut scheduler = Scheduler::new(AtomTable::default(), table);
        scheduler
            .vm_settings()
            .set_native_name_encoding(Some(NativeNameEncoding::Utf8));
        scheduler
            .vm_settings()
            .set_filename_warning_mode(Some(warning_mode(mode)));
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate warning fixture");
        Self { scheduler, module }
    }

    fn spawn(&mut self, function: &str, args: &[EtfTerm]) -> dreamvm_term::Pid {
        let function = self.scheduler.atom_table().intern(function).unwrap();
        let args = args
            .iter()
            .map(|arg| {
                dreamvm_etf::etf_to_dream(arg, self.scheduler.atom_table())
                    .expect("convert fixture argument")
            })
            .collect();
        self.scheduler.spawn_activated_module(
            Arc::clone(&self.module),
            EntryPoint { function, args },
            SpawnOpts::default(),
        )
    }

    fn drive_until_exit(&mut self, target: &dreamvm_term::Pid) -> EtfTerm {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, reason, value) if &pid == target => {
                    assert_eq!(reason, SchedulerExitReason::Normal);
                    return dreamvm_etf::dream_to_etf(&value)
                        .expect("default fixture result projects to ETF");
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("default warning fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving default warning fixture")
                }
                _ => std::thread::yield_now(),
            }
        }
        panic!("default warning fixture exceeded its scheduler budget")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scenario {
    fn new(mode: &str) -> Self {
        let table = fixture_bif_table();
        let module = lower_fixture(&table);
        let mut scheduler = Scheduler::new(AtomTable::default(), table);
        scheduler
            .vm_settings()
            .set_native_name_encoding(Some(NativeNameEncoding::Utf8));
        scheduler
            .vm_settings()
            .set_filename_warning_mode(Some(warning_mode(mode)));
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate selected warning fixture");
        Self { scheduler, module }
    }

    fn spawn(&mut self, function: &str, args: &[EtfTerm]) -> DreamPid {
        let function = self.scheduler.atom_table().intern(function).unwrap();
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare selected warning fixture arguments");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.module), entry, SpawnOpts::default())
    }

    fn drive_until_exit(&mut self, target: &DreamPid) -> EtfTerm {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, reason, value) if &pid == target => {
                    assert!(matches!(reason, SchedulerExitReason::Normal));
                    return dreamvm_etf::owned_to_etf(value)
                        .expect("selected fixture result projects to ETF");
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error {
                        let (class, _, reason, stack) = exception.into_parts();
                        panic!(
                            "selected warning fixture raised {class:?}: reason={:?} stack={:?}",
                            dreamvm_etf::owned_to_etf(reason),
                            dreamvm_etf::owned_to_etf(stack),
                        );
                    }
                    panic!("selected warning fixture raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected warning fixture")
                }
                RunResult::Drained => {
                    let _ = self.scheduler.park_for_pending_trap(1);
                }
                _ => std::thread::yield_now(),
            }
        }
        panic!("selected warning fixture exceeded its scheduler budget")
    }

    #[cfg(feature = "test-observability")]
    fn drive_until_status(&mut self, target: &DreamPid, wanted: ProcessStatus) {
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

    #[cfg(feature = "test-observability")]
    fn drive_until_direct_trap(&mut self, target: &DreamPid) {
        for _ in 0..DRIVE_BUDGET {
            if self.scheduler.test_with_resident(target, |process| {
                process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some()
            }) == Some(true)
            {
                return;
            }
            match self.scheduler.run_one() {
                RunResult::Exited(pid, reason, _) if &pid == target => {
                    panic!("fixture process exited before its direct trap: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("fixture process raised before its direct trap: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while waiting for direct trap")
                }
                RunResult::Drained => {
                    let _ = self.scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        panic!("fixture process did not park its direct trap")
    }

    #[cfg(feature = "test-observability")]
    fn drive_until_exits(&mut self, awaited: &[DreamPid]) -> Vec<(DreamPid, EtfTerm)> {
        let mut exits = Vec::new();
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, reason, value)
                    if awaited.iter().any(|awaited| awaited == &pid) =>
                {
                    assert!(
                        matches!(reason, SchedulerExitReason::Normal),
                        "awaited fixture process {pid:?} exited abnormally: {reason:?}"
                    );
                    if !exits.iter().any(|(exited, _)| exited == &pid) {
                        exits.push((
                            pid,
                            dreamvm_etf::owned_to_etf(value)
                                .expect("selected fixture result projects to ETF"),
                        ));
                    }
                }
                RunResult::Exception(pid, error)
                    if awaited.iter().any(|awaited| awaited == &pid) =>
                {
                    panic!("awaited fixture process {pid:?} raised: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving fixture processes")
                }
                RunResult::Drained => {
                    let _ = self.scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
            if awaited
                .iter()
                .all(|pid| exits.iter().any(|(exited, _)| exited == pid))
            {
                return exits;
            }
        }
        let missing = awaited
            .iter()
            .filter(|pid| !exits.iter().any(|(exited, _)| exited == *pid))
            .collect::<Vec<_>>();
        panic!("fixture processes did not exit within the drive budget: {missing:?}")
    }
}

fn run_dream_mode(dir: &StagedDir, mode: &str, before: &EtfTerm) -> EtfTerm {
    let mut scenario = Scenario::new(mode);
    let entry = scenario.spawn(
        "mode_snapshot",
        &[dir.etf_path(), atom(mode), before.clone()],
    );
    let logger = scenario
        .scheduler
        .atom_table()
        .intern("logger")
        .expect("intern OTP logger registered name");
    scenario
        .scheduler
        .register_name(logger, entry.clone())
        .expect("register the exact mode caller as logger");
    scenario.drive_until_exit(&entry)
}

fn assert_normalized_snapshot(value: &EtfTerm, mode: &str) {
    let EtfTerm::Tuple(fields) = value else {
        panic!("{mode} snapshot must be a tuple: {value:?}");
    };
    assert_eq!(fields.len(), 6, "{mode} snapshot arity");
    assert_eq!(fields[0], atom(mode));
    assert_eq!(fields[3], atom("true"), "mode-specific policy and order");
    assert_eq!(fields[5], atom("true"), "no extra warning messages");

    let EtfTerm::List { elements, tail } = &fields[1] else {
        panic!("normalized list_dir_all result must be a list")
    };
    assert_eq!(**tail, EtfTerm::Nil);
    assert_eq!(elements.len(), 4);
    assert_eq!(
        elements
            .iter()
            .filter(|entry| matches!(entry, EtfTerm::Binary(_)))
            .count(),
        2,
        "two raw invalid names remain visible through list_dir_all",
    );

    let warnings: &[EtfTerm] = match &fields[4] {
        EtfTerm::Nil => &[],
        EtfTerm::List { elements, tail } => {
            assert_eq!(**tail, EtfTerm::Nil);
            elements
        }
        other => panic!("normalized warnings must be a list: {other:?}"),
    };
    assert_eq!(warnings.len(), usize::from(mode == "warning") * 2);
    for warning in warnings {
        let EtfTerm::Tuple(parts) = warning else {
            panic!("normalized warning must be a tuple: {warning:?}")
        };
        assert_eq!(parts.len(), 7);
        assert!(matches!(parts[0], EtfTerm::Binary(_)));
        assert!(parts[1..].iter().all(|part| part == &atom("true")));
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("build selected warning oracle runtime")
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn block_only_runtime_worker() -> mpsc::Sender<()> {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let _worker = tokio::task::spawn_blocking(move || {
        started_tx.send(()).expect("report blocking worker start");
        release_rx.recv().expect("release blocking worker");
    });
    started_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the sole blocking worker starts");
    release_tx
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn proper_list(value: &EtfTerm) -> &[EtfTerm] {
    match value {
        EtfTerm::Nil => &[],
        EtfTerm::List { elements, tail } => {
            assert_eq!(**tail, EtfTerm::Nil, "fixture values use proper lists");
            elements
        }
        other => panic!("expected proper list, found {other:?}"),
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn exit_value<'a>(exits: &'a [(DreamPid, EtfTerm)], pid: &DreamPid) -> &'a EtfTerm {
    &exits
        .iter()
        .find(|(exited, _)| exited == pid)
        .unwrap_or_else(|| panic!("missing exit value for {pid:?}"))
        .1
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn invalid_names_in_warning_order(before: &EtfTerm) -> Vec<EtfTerm> {
    let mut invalid = proper_list(before)
        .iter()
        .filter(|name| matches!(name, EtfTerm::Binary(_)))
        .cloned()
        .collect::<Vec<_>>();
    invalid.reverse();
    invalid
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn assert_list_dir_result(value: &EtfTerm, before: &EtfTerm) {
    let EtfTerm::Tuple(fields) = value else {
        panic!("list_dir result must be a tuple: {value:?}")
    };
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0], atom("ok"));
    let expected = proper_list(before)
        .iter()
        .filter(|name| matches!(name, EtfTerm::List { .. }))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(proper_list(&fields[1]), expected.as_slice());
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn map_value<'a>(map: &'a [(EtfTerm, EtfTerm)], key: &str) -> &'a EtfTerm {
    map.iter()
        .find_map(|(candidate, value)| (candidate == &atom(key)).then_some(value))
        .unwrap_or_else(|| panic!("warning metadata contains {key}"))
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn assert_warning_message(
    value: &EtfTerm,
    raw_name: &EtfTerm,
    caller: &DreamPid,
    group_leader: &DreamPid,
) {
    let EtfTerm::Tuple(fields) = value else {
        panic!("logger warning must be a tuple: {value:?}")
    };
    assert_eq!(fields.len(), 5);
    assert_eq!(fields[0], atom("log"));
    assert_eq!(fields[1], atom("warning"));
    assert_eq!(
        proper_list(&fields[2])
            .iter()
            .map(|byte| match byte {
                EtfTerm::SmallInteger(byte) => *byte,
                other => panic!("warning format is a charlist: {other:?}"),
            })
            .collect::<Vec<_>>(),
        b"Non-unicode filename ~p ignored\n"
    );
    assert_eq!(proper_list(&fields[3]), std::slice::from_ref(raw_name));
    let EtfTerm::Map(metadata) = &fields[4] else {
        panic!("warning metadata must be a map: {:?}", fields[4])
    };
    assert_eq!(metadata.len(), 4, "OTP warning metadata has four keys");
    assert_eq!(map_value(metadata, "pid"), &EtfTerm::Pid(caller.to_erly()));
    assert_eq!(
        map_value(metadata, "gl"),
        &EtfTerm::Pid(group_leader.to_erly())
    );
    assert!(matches!(
        map_value(metadata, "time"),
        EtfTerm::SmallInteger(_) | EtfTerm::Integer(_) | EtfTerm::BigInt(_)
    ));
    assert_eq!(
        map_value(metadata, "error_logger"),
        &EtfTerm::Map(vec![(atom("tag"), atom("warning_msg"))])
    );
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn logger_name(scenario: &mut Scenario) -> dreamvm_term::AtomIndex {
    scenario
        .scheduler
        .atom_table()
        .intern("logger")
        .expect("intern OTP logger registered name")
}

#[test]
fn real_beam_call_shapes_use_the_production_list_dir_bif() {
    let module = lower_fixture(&fixture_bif_table());
    assert_list_dir_call_shape(&module, "call_then_mark", 2, false);
    assert_list_dir_call_shape(&module, "list_tail", 1, true);
}

#[test]
fn warning_ignore_and_error_modes_match_pinned_otp_exactly() {
    let dir = StagedDir::new();
    for mode in ["warning", "ignore", "error"] {
        let (before, otp) = run_pinned_otp_mode(&dir.0, mode);
        let dream = run_dream_mode(&dir, mode, &before);
        assert_normalized_snapshot(&otp, mode);
        assert_eq!(dream, otp, "DREAM +fnu mode {mode} must match pinned OTP");
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn delayed_completion_uses_current_logger_and_group_leader_in_warning_order() {
    let runtime = selected_runtime();
    let _runtime = runtime.enter();
    let release = block_only_runtime_worker();
    let dir = StagedDir::new();
    let (before, _) = run_pinned_otp_mode(&dir.0, "warning");
    let expected_warnings = invalid_names_in_warning_order(&before);

    let mut scenario = Scenario::new("warning");
    let collector = scenario.spawn("collect", &[EtfTerm::SmallInteger(3)]);
    scenario.drive_until_status(&collector, ProcessStatus::Waiting);
    let old_logger = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let current_group_leader = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let name = logger_name(&mut scenario);
    scenario
        .scheduler
        .register_name(name.clone(), old_logger.clone())
        .expect("register the logger visible at trap admission");

    let caller = scenario.spawn(
        "call_then_mark",
        &[dir.etf_path(), EtfTerm::Pid(collector.to_erly())],
    );
    scenario
        .scheduler
        .test_with_resident_mut_preserving_membership(&caller, |process| {
            process.group_leader = Some(old_logger.clone());
        })
        .expect("caller is resident before its first slot");
    scenario.drive_until_direct_trap(&caller);
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&old_logger, |process| process.inbox.message_len()),
        Some(0),
        "no warning publishes before dirty completion"
    );

    scenario
        .scheduler
        .test_with_resident_mut_preserving_membership(&caller, |process| {
            process.group_leader = Some(current_group_leader.clone());
        })
        .expect("caller remains resident while trap parked");
    assert!(
        scenario
            .scheduler
            .test_with_resident_ops(|residents| residents.unregister_name(&name))
    );
    scenario
        .scheduler
        .register_name(name, collector.clone())
        .expect("register the logger current at settlement");
    release.send(()).expect("release dirty completion");
    let exits = scenario.drive_until_exits(&[caller.clone(), collector.clone()]);
    assert_list_dir_result(exit_value(&exits, &caller), &before);
    let messages = proper_list(exit_value(&exits, &collector));
    assert_eq!(messages.len(), 3);
    for (message, raw) in messages[..2].iter().zip(&expected_warnings) {
        assert_warning_message(message, raw, &caller, &current_group_leader);
    }
    assert_eq!(
        messages[2],
        EtfTerm::Tuple(vec![
            atom("list_dir_returned"),
            EtfTerm::Pid(caller.to_erly())
        ]),
        "all warnings settle before the caller resumes and sends its marker"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&old_logger, |process| process.inbox.message_len()),
        Some(0),
        "the registration visible at trap admission receives nothing"
    );
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn one_shot_prepublication_refusal_retries_without_syscall_or_warning_replay() {
    let runtime = selected_runtime();
    let _runtime = runtime.enter();
    let dir = StagedDir::single_warning();
    let (before, _) = run_pinned_otp_mode(&dir.0, "warning");
    let expected_warnings = invalid_names_in_warning_order(&before);
    assert_eq!(expected_warnings.len(), 1);

    let mut scenario = Scenario::new("warning");
    let collector = scenario.spawn("collect", &[EtfTerm::SmallInteger(2)]);
    scenario.drive_until_status(&collector, ProcessStatus::Waiting);
    let group_leader = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let name = logger_name(&mut scenario);
    scenario
        .scheduler
        .register_name(name, collector.clone())
        .expect("register retry fixture logger");
    assert_eq!(
        scenario
            .scheduler
            .test_take_prim_file_list_dir_resume_observation(),
        (0, 0),
        "the thread-local refusal observation begins empty"
    );
    scenario
        .scheduler
        .test_force_next_prim_file_list_dir_prepublication_refusal();

    let caller = scenario.spawn(
        "call_then_mark",
        &[dir.etf_path(), EtfTerm::Pid(collector.to_erly())],
    );
    scenario
        .scheduler
        .test_with_resident_mut_preserving_membership(&caller, |process| {
            process.group_leader = Some(group_leader.clone());
        })
        .expect("retry caller is resident before its first slot");

    let mut refused = false;
    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exited(pid, _, _) if pid == caller || pid == collector => {
                panic!("no fixture process may exit before the forced refusal is observed")
            }
            RunResult::Exception(pid, error) if pid == caller || pid == collector => {
                panic!("fixture process raised before forced refusal: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated before forced refusal")
            }
            RunResult::Drained => {
                let _ = scenario.scheduler.park_for_pending_trap(1);
            }
            _ => {}
        }
        if scenario
            .scheduler
            .test_take_prim_file_list_dir_resume_observation()
            == (1, 0)
        {
            refused = true;
            break;
        }
    }
    assert!(
        refused,
        "the purpose terminal reaches its one forced refusal"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&caller, |process| process.status.clone()),
        Some(ProcessStatus::TrapWaiting)
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&caller, |process| process.pending_trap.is_some()),
        Some(true),
        "refusal republishes the same native trap for destination retry"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&collector, |process| process.inbox.message_len()),
        Some(0),
        "refusal publishes neither warning nor return marker"
    );

    let moved = dir.0.with_extension("moved-after-refusal");
    fs::rename(&dir.0, &moved).expect("remove the source path after worker completion");
    let exits = scenario.drive_until_exits(&[caller.clone(), collector.clone()]);
    let _ = fs::remove_dir_all(&moved);
    assert_eq!(
        scenario
            .scheduler
            .test_take_prim_file_list_dir_resume_observation(),
        (1, 1),
        "retry reuses the retained result and commits its one warning once"
    );
    assert_list_dir_result(exit_value(&exits, &caller), &before);
    let messages = proper_list(exit_value(&exits, &collector));
    assert_eq!(messages.len(), 2);
    assert_warning_message(&messages[0], &expected_warnings[0], &caller, &group_leader);
    assert_eq!(
        messages[1],
        EtfTerm::Tuple(vec![
            atom("list_dir_returned"),
            EtfTerm::Pid(caller.to_erly())
        ]),
        "one warning precedes the single resumed continuation"
    );
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn one_refused_caller_does_not_starve_an_unrelated_ready_trap() {
    let runtime = selected_runtime();
    let _runtime = runtime.enter();
    let release = block_only_runtime_worker();
    let refused_dir = StagedDir::single_warning();
    let unrelated_dir = StagedDir::single_warning();
    let (refused_before, _) = run_pinned_otp_mode(&refused_dir.0, "warning");
    let (unrelated_before, _) = run_pinned_otp_mode(&unrelated_dir.0, "warning");

    let mut scenario = Scenario::new("warning");
    let logger = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let refused_observer = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let unrelated_observer = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let name = logger_name(&mut scenario);
    scenario
        .scheduler
        .register_name(name, logger.clone())
        .expect("register concurrent refusal logger");

    let refused = scenario.spawn(
        "call_then_mark",
        &[
            refused_dir.etf_path(),
            EtfTerm::Pid(refused_observer.to_erly()),
        ],
    );
    scenario.drive_until_direct_trap(&refused);
    let unrelated = scenario.spawn(
        "call_then_mark",
        &[
            unrelated_dir.etf_path(),
            EtfTerm::Pid(unrelated_observer.to_erly()),
        ],
    );
    scenario.drive_until_direct_trap(&unrelated);

    let (workers_done_tx, workers_done_rx) = mpsc::channel();
    let _after_both = tokio::task::spawn_blocking(move || {
        workers_done_tx
            .send(())
            .expect("report queued list_dir workers complete");
    });
    assert_eq!(
        scenario
            .scheduler
            .test_take_prim_file_list_dir_resume_observation(),
        (0, 0)
    );
    scenario
        .scheduler
        .test_force_next_prim_file_list_dir_prepublication_refusal();
    release.send(()).expect("release concurrent completions");
    workers_done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("both earlier single-worker list_dir jobs finish before the poll");

    match scenario.scheduler.run_one() {
        RunResult::Yielded(pid) if pid == unrelated => {}
        other => panic!("the unrelated ready caller runs in the refusal slot: {other:?}"),
    }
    assert_eq!(
        scenario
            .scheduler
            .test_take_prim_file_list_dir_resume_observation(),
        (2, 1),
        "one refused and one unrelated ready destination are each attempted once"
    );
    assert_eq!(
        scenario.scheduler.test_with_resident(&refused, |process| {
            (process.status.clone(), process.pending_trap.is_some())
        }),
        Some((ProcessStatus::TrapWaiting, true)),
        "only the refused caller stays parked for the next slot"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&unrelated, |process| {
                (process.status.clone(), process.pending_trap.is_some())
            }),
        Some((ProcessStatus::Runnable, false)),
        "the unrelated terminal settles and returns to the run lane in the same slot"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&logger, |process| process.inbox.message_len()),
        Some(1),
        "only the unrelated warning commits in the refusal slot"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&refused_observer, |process| process.inbox.message_len()),
        Some(0)
    );
    let exits = scenario.drive_until_exits(&[refused.clone(), unrelated.clone()]);
    assert_list_dir_result(exit_value(&exits, &refused), &refused_before);
    assert_list_dir_result(exit_value(&exits, &unrelated), &unrelated_before);
    assert_eq!(
        scenario
            .scheduler
            .test_take_prim_file_list_dir_resume_observation(),
        (1, 1),
        "the refused caller commits once in the next slot"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&logger, |process| process.inbox.message_len()),
        Some(2)
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&refused_observer, |process| process.inbox.message_len()),
        Some(1)
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&unrelated_observer, |process| process.inbox.message_len()),
        Some(1)
    );
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn absent_and_dying_loggers_drop_warnings_without_losing_the_return() {
    let runtime = selected_runtime();
    let _runtime = runtime.enter();
    let dir = StagedDir::new();
    let (before, _) = run_pinned_otp_mode(&dir.0, "warning");

    let mut absent = Scenario::new("warning");
    let absent_observer = absent.spawn("collect", &[EtfTerm::SmallInteger(1)]);
    absent.drive_until_status(&absent_observer, ProcessStatus::Waiting);
    let absent_caller = absent.spawn(
        "call_then_mark",
        &[dir.etf_path(), EtfTerm::Pid(absent_observer.to_erly())],
    );
    let absent_exits = absent.drive_until_exits(&[absent_caller.clone(), absent_observer.clone()]);
    assert_list_dir_result(exit_value(&absent_exits, &absent_caller), &before);
    assert_eq!(
        proper_list(exit_value(&absent_exits, &absent_observer)),
        &[EtfTerm::Tuple(vec![
            atom("list_dir_returned"),
            EtfTerm::Pid(absent_caller.to_erly())
        ])],
        "an absent logger drops warnings but the caller still resumes once"
    );

    let release = block_only_runtime_worker();
    let mut dying = Scenario::new("warning");
    let dying_observer = dying.spawn("collect", &[EtfTerm::SmallInteger(1)]);
    dying.drive_until_status(&dying_observer, ProcessStatus::Waiting);
    let dying_logger = dying.scheduler.test_admit_resident(SpawnOpts::default());
    let name = logger_name(&mut dying);
    dying
        .scheduler
        .register_name(name, dying_logger.clone())
        .expect("register the logger that dies before settlement");
    let dying_caller = dying.spawn(
        "call_then_mark",
        &[dir.etf_path(), EtfTerm::Pid(dying_observer.to_erly())],
    );
    dying.drive_until_direct_trap(&dying_caller);
    dying
        .scheduler
        .terminate_process(&dying_logger, ExitReason::Kill);
    for _ in 0..DRIVE_BUDGET {
        if !dying.scheduler.is_alive(&dying_logger) {
            break;
        }
        match dying.scheduler.run_one() {
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while retiring the registered logger")
            }
            _ => {}
        }
    }
    assert!(
        !dying.scheduler.is_alive(&dying_logger),
        "the registered logger is observably dying before settlement"
    );
    release.send(()).expect("release dying-logger completion");
    let dying_exits = dying.drive_until_exits(&[dying_caller.clone(), dying_observer.clone()]);
    assert_list_dir_result(exit_value(&dying_exits, &dying_caller), &before);
    assert_eq!(
        proper_list(exit_value(&dying_exits, &dying_observer)),
        &[EtfTerm::Tuple(vec![
            atom("list_dir_returned"),
            EtfTerm::Pid(dying_caller.to_erly())
        ])],
        "a logger which dies before settlement receives nothing and does not block return"
    );
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn caller_cancellation_retires_the_trap_without_late_warning_or_return() {
    let runtime = selected_runtime();
    let _runtime = runtime.enter();
    let release = block_only_runtime_worker();
    let dir = StagedDir::new();
    let mut scenario = Scenario::new("warning");
    let logger = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let observer = scenario.scheduler.test_admit_resident(SpawnOpts::default());
    let name = logger_name(&mut scenario);
    scenario
        .scheduler
        .register_name(name, logger.clone())
        .expect("register cancellation fixture logger");
    let caller = scenario.spawn(
        "call_then_mark",
        &[dir.etf_path(), EtfTerm::Pid(observer.to_erly())],
    );
    scenario.drive_until_direct_trap(&caller);
    scenario
        .scheduler
        .terminate_process(&caller, ExitReason::Kill);
    for _ in 0..DRIVE_BUDGET {
        if !scenario.scheduler.test_contains_resident(&caller) {
            break;
        }
        match scenario.scheduler.run_one() {
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while retiring canceled caller")
            }
            _ => {}
        }
    }
    assert!(
        !scenario.scheduler.test_contains_resident(&caller),
        "caller retirement consumes its parked holder"
    );
    assert!(
        !scenario
            .scheduler
            .test_has_parked_direct_process_bif_trap(&caller),
        "no interpreter continuation survives caller retirement"
    );
    release.send(()).expect("release canceled dirty completion");
    for _ in 0..1_000 {
        match scenario.scheduler.run_one() {
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while draining canceled completion")
            }
            RunResult::Drained => {
                let _ = scenario.scheduler.park_for_pending_trap(1);
            }
            _ => {}
        }
    }
    assert_eq!(
        scenario
            .scheduler
            .test_take_prim_file_list_dir_resume_observation(),
        (0, 0),
        "retirement prevents every destination attempt and warning commit"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&logger, |process| process.inbox.message_len()),
        Some(0),
        "a canceled caller publishes no late warning"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&observer, |process| process.inbox.message_len()),
        Some(0),
        "a canceled caller never reaches its post-return marker"
    );
}
