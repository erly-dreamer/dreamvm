#![cfg(feature = "beam")]

//! End-to-end coverage for module loading with `on_load` hooks.
//!
//! These tests exercise candidate visibility, single-flight caller parking,
//! hook success and rollback, strict native imports, and native wrappers using
//! committed BEAM fixtures.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &dreamvm_term::Pid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, BifVisibility, NativeCall, NativeOutcome,
};
use dreamvm_boot_image::{
    ArchiveSha256, BootImage, BootImageHeader, DecodeLimits, EntryPath, ModuleInput,
    SchemaVersions, SourceIdentity, SourceLocator, SourceRole, VirtualRoot,
};
use dreamvm_code_server::{
    BootImageAdmission, CodePath, EMBEDDED_OTP_ROOT, EmbeddedArchive, prepare_resolved_module,
};
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{AtomAdmissionPlan, DreamModule, encode_relocatable_module, lower};
use dreamvm_loader::RawBeamSha256;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::OwnedTerm;
use erly_etf::Term as EtfTerm;

dreamvm_nif::inventory::submit! {
    dreamvm_nif::imports::BeamImportRegistration {
        module: "on_load_ok",
        function: "required_by_native_import",
        arity: 0,

    }
}

fn bif_table_with_persistent_term() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries(dreamvm_persistent_term::BIF_REGISTRY.iter().copied());
    table
}

fn drive_to_exit(sched: &mut Scheduler, entry_pid: &dreamvm_term::Pid) -> EtfTerm {
    for _ in 0..10_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry_pid => {
                return owned_to_etf(value).expect("portable on_load result");
            }
            RunResult::Exception(pid, err) if &pid == entry_pid => {
                panic!("entry pid raised: {err:?}")
            }
            RunResult::Drained => sched.park_for_io_public(10),
            RunResult::NodeTerminated(r) => panic!("node terminated: {r:?}"),
            _ => {}
        }
    }
    panic!("entry pid did not exit within 10_000 slots")
}

fn fixture_module(_sched: &Scheduler, name: &str) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("parse committed driver fixture");
    lower(&repr, &BifTable::new()).expect("lower committed driver fixture")
}

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-on-load-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

fn sched_with_code_path(dir: &std::path::Path) -> Scheduler {
    let sched = Scheduler::new(AtomTable::default(), bif_table_with_persistent_term())
        .expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    sched
}

fn accepted_on_load_image_path(bifs: &BifTable) -> CodePath {
    const ENTRY: &str = "lib/test-1/ebin/on_load_ok.beam";
    let raw = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    let mut zip_bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut zip_bytes);
        let mut zip = zip::ZipWriter::new(cursor);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file(ENTRY, options).unwrap();
        zip.write_all(raw).unwrap();
        zip.finish().unwrap();
    }
    let source = SourceIdentity::new(
        SourceLocator::new(
            SourceRole::OtpRuntime,
            VirtualRoot::new(EMBEDDED_OTP_ROOT).unwrap(),
        ),
        ArchiveSha256::digest(&zip_bytes),
    );
    let repr = dreamvm_loader::parse_beam(raw).unwrap();
    let module = lower(&repr, bifs).unwrap();
    let plan = AtomAdmissionPlan::for_image(&module.atom_image);
    let payload = encode_relocatable_module(&module, bifs).unwrap();
    let image = BootImage::build(
        BootImageHeader {
            schemas: SchemaVersions::CURRENT,
            otp_release: "29.0.5".to_owned(),
        },
        vec![source.clone()],
        vec![ModuleInput {
            source,
            entry: EntryPath::new(ENTRY).unwrap(),
            raw_beam_sha256: RawBeamSha256::digest(raw),
            loaded: repr.loaded_info(),
            type_chunk_version: repr.type_chunk_version,
            atom_plan: plan,
            payload,
        }],
        DecodeLimits::default(),
    )
    .unwrap();
    let ebin = std::path::Path::new(EMBEDDED_OTP_ROOT).join("lib/test-1/ebin");
    let mut path = CodePath::from_dirs([ebin]);
    path.add_embedded_archive(EmbeddedArchive::from_zip_bytes(
        zip_bytes,
        EMBEDDED_OTP_ROOT,
    ));
    path.attach_boot_image(image.canonical_bytes().to_vec(), "29.0.5")
        .unwrap();
    path
}

#[test]
fn accepted_image_executes_on_load_before_the_module_becomes_visible() {
    let bifs = bif_table_with_persistent_term();
    let path = accepted_on_load_image_path(&bifs);
    let name = erly_symbols::Atom::from_utf8(b"on_load_ok").unwrap();
    let resolved = path.resolve_module(&name).unwrap().unwrap();
    let prepared = prepare_resolved_module(&name, &resolved, &bifs).unwrap();
    assert!(matches!(prepared.admission, BootImageAdmission::Accepted));

    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    *sched.code_path_mut() = path;
    let driver = fixture_module(&sched, "on_load_driver");
    let driver = sched
        .activate_portable_module(Arc::new(driver))
        .expect("activate exact driver owner");
    let entry_pid = sched.spawn_activated_module(
        driver,
        EntryPoint {
            function: sched.atom_table().intern("run").unwrap(),
            args: vec![OwnedTerm::portable_atom(name.clone())],
        },
        SpawnOpts::default(),
    );
    assert_eq!(
        drive_to_exit(&mut sched, &entry_pid),
        EtfTerm::SmallInteger(42)
    );
    let module_idx = sched.atom_table().intern("on_load_ok").unwrap();
    assert!(sched.acquire_current_dispatch_module(&module_idx).is_some());

    let key = OwnedTerm::portable_atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").unwrap());
    let expected = OwnedTerm::portable_atom(erly_symbols::Atom::from_utf8(b"on_load_ran").unwrap());
    assert_eq!(
        sched
            .persistent_term_table()
            .lookup(key)
            .unwrap_or_else(|_| panic!("persistent term lookup must succeed"))
            .map(|value| owned_to_etf(value).expect("portable stored value")),
        Some(owned_to_etf(expected).expect("portable expected value"))
    );
}

#[test]
fn auto_load_runs_on_load_before_resuming_caller() {
    let dir = unique_tmpdir("autoload_on_load");

    let on_load_bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    std::fs::write(dir.join("on_load_ok.beam"), on_load_bytes).expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);

    let driver_module = fixture_module(&sched, "on_load_driver");
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let on_load_ok_atom = OwnedTerm::portable_atom(erly_symbols::Atom::known("on_load_ok"));
    let entry_pid = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: run_fn,
            args: vec![on_load_ok_atom],
        },
        SpawnOpts::default(),
    );

    assert!(
        matches!(sched.run_one(), RunResult::Waiting(pid) if pid == entry_pid),
        "the first caller must park while the ordinary on_load process runs"
    );
    let module_idx = sched.atom_table().intern("on_load_ok").unwrap();
    assert!(sched.acquire_current_dispatch_module(&module_idx).is_none());

    let result = drive_to_exit(&mut sched, &entry_pid);

    assert_eq!(
        result,
        EtfTerm::SmallInteger(42),
        "auto-loaded on_load module must return 42"
    );

    let key =
        OwnedTerm::portable_atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = sched
        .persistent_term_table()
        .lookup(key)
        .unwrap_or_else(|_| panic!("persistent term lookup must succeed"));
    assert!(
        stored.is_some(),
        "on_load side effect must be visible after auto-load"
    );
}

#[test]
fn concurrent_auto_load_callers_wait_for_the_same_hook_flight() {
    let dir = unique_tmpdir("autoload_waiters");
    std::fs::write(
        dir.join("on_load_ok.beam"),
        dreamvm_test_fixtures::fixture_bytes("on_load_ok"),
    )
    .expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);
    let driver_module = fixture_module(&sched, "on_load_waiter_driver");
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");
    let run = sched.atom_table().intern("run").unwrap();
    let first = sched.spawn_activated_module(
        Arc::clone(&driver_module),
        EntryPoint {
            function: run.clone(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let second = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: run,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );

    assert!(matches!(sched.run_one(), RunResult::Waiting(pid) if pid == first));
    assert!(matches!(sched.run_one(), RunResult::Waiting(pid) if pid == second));
    let name = erly_symbols::Atom::from_utf8(b"on_load_ok").unwrap();

    let mut results = Vec::new();
    for _ in 0..100 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == first || pid == second => {
                results.push(owned_to_etf(value).expect("portable waiter result"));
                if results.len() == 2 {
                    break;
                }
            }
            RunResult::Drained => sched.park_for_io_public(10),
            _ => {}
        }
    }
    assert_eq!(
        results,
        vec![EtfTerm::SmallInteger(42), EtfTerm::SmallInteger(42)]
    );
    assert!(sched.code_server().pending_module(&name).is_none());
    assert!(sched.code_server().is_loaded(&name));
}

#[test]
fn sibling_schedulers_share_the_flight_and_wake_both_callers() {
    let dir = unique_tmpdir("autoload_sibling_waiters");
    std::fs::write(
        dir.join("on_load_ok.beam"),
        dreamvm_test_fixtures::fixture_bytes("on_load_ok"),
    )
    .expect("write on_load_ok.beam");

    let mut primary = sched_with_code_path(&dir);
    let driver_module = fixture_module(&primary, "on_load_waiter_driver");
    let driver_module = primary
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");

    let placement = Arc::new(Mutex::new(HashMap::<LocalPidKey, usize>::new()));
    let resolver_placement = Arc::clone(&placement);
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid| {
            *resolver_placement
                .lock()
                .expect("placement lock")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    let mut schedulers = set.into_schedulers();
    let run = schedulers[0].atom_table().intern("run").unwrap();
    let first = schedulers[0].spawn_activated_module(
        Arc::clone(&driver_module),
        EntryPoint {
            function: run.clone(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    placement
        .lock()
        .unwrap()
        .insert(local_pid_key(&first, schedulers[0].vm_identity_domain()), 0);
    let second = schedulers[1].spawn_activated_module(
        driver_module,
        EntryPoint {
            function: run,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    placement.lock().unwrap().insert(
        local_pid_key(&second, schedulers[1].vm_identity_domain()),
        1,
    );

    let barrier = Arc::new(Barrier::new(2));
    let mut threads = Vec::new();
    for (mut scheduler, target) in schedulers.into_iter().zip([first, second]) {
        let barrier = Arc::clone(&barrier);
        threads.push(
            std::thread::Builder::new()
                .name("sibling-on-load".into())
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn(move || {
                    barrier.wait();
                    for _ in 0..10_000 {
                        match scheduler.run_one() {
                            RunResult::Exited(pid, _, value) if pid == target => {
                                return owned_to_etf(value).expect("portable sibling result")
                                    == EtfTerm::SmallInteger(42);
                            }
                            RunResult::Exception(pid, error) if pid == target => {
                                panic!("autoload caller raised: {error:?}")
                            }
                            RunResult::Drained => {
                                std::thread::sleep(std::time::Duration::from_millis(1));
                            }
                            _ => {}
                        }
                    }
                    panic!("sibling autoload caller did not finish")
                })
                .expect("spawn sibling BEAM scheduler"),
        );
    }
    let results = threads
        .into_iter()
        .map(|thread| thread.join().expect("scheduler thread"))
        .collect::<Vec<_>>();
    assert_eq!(results, vec![true, true]);
}

#[test]
fn auto_load_non_ok_hook_aborts_candidate_and_resumes_caller_with_undef() {
    let dir = unique_tmpdir("autoload_on_load_fail");
    std::fs::write(
        dir.join("on_load_fail.beam"),
        dreamvm_test_fixtures::fixture_bytes("on_load_fail"),
    )
    .expect("write on_load_fail.beam");

    let mut sched = sched_with_code_path(&dir);
    let driver_module = fixture_module(&sched, "on_load_fail_driver");
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");
    let entry_pid = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: sched.atom_table().intern("run").unwrap(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert!(
        matches!(sched.run_one(), RunResult::Waiting(pid) if pid == entry_pid),
        "the caller parks before the hook result is known"
    );

    let exception = (0..100)
        .find_map(|_| match sched.run_one() {
            RunResult::Exception(
                pid,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if pid == entry_pid => Some(exception),
            RunResult::Exception(pid, error) if pid == entry_pid => {
                panic!("caller raised an unexpected interpreter error: {error:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                None
            }
            _ => None,
        })
        .expect("the aborted load must resume the caller and raise undef");
    let (class, _, reason, _) = exception.into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    assert_eq!(
        atom_name(&owned_to_etf(reason).expect("portable exception reason")),
        Some("undef")
    );
    let name = erly_symbols::Atom::from_utf8(b"on_load_fail").unwrap();
    let idx = sched.atom_table().intern("on_load_fail").unwrap();
    assert!(sched.code_server().pending_module(&name).is_none());
    assert!(!sched.code_server().is_loaded(&name));
    assert!(sched.acquire_current_dispatch_module(&idx).is_none());
}

#[test]
fn strict_import_rejection_happens_before_on_load_side_effects() {
    let dir = unique_tmpdir("autoload_strict_import");
    std::fs::write(
        dir.join("on_load_ok.beam"),
        dreamvm_test_fixtures::fixture_bytes("on_load_ok"),
    )
    .expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);
    sched.native_import_state().set_strict_imports(true);
    let driver_module = fixture_module(&sched, "on_load_waiter_driver");
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");
    let entry_pid = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: sched.atom_table().intern("run").unwrap(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );

    assert!(matches!(sched.run_one(), RunResult::Waiting(pid) if pid == entry_pid));
    let mut rejected = false;
    for _ in 0..100 {
        match sched.run_one() {
            RunResult::Exception(pid, _) if pid == entry_pid => {
                rejected = true;
                break;
            }
            RunResult::Drained => sched.park_for_io_public(10),
            _ => {}
        }
    }
    assert!(
        rejected,
        "strict import violation must resume and reject caller"
    );

    let key =
        OwnedTerm::portable_atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    assert!(
        sched
            .persistent_term_table()
            .lookup(key)
            .unwrap_or_else(|_| panic!("persistent term lookup must succeed"))
            .is_none(),
        "a strictly rejected candidate must not run its on_load hook"
    );
    let name = erly_symbols::Atom::from_utf8(b"on_load_ok").unwrap();
    let idx = sched.atom_table().intern("on_load_ok").unwrap();
    assert!(sched.code_server().pending_module(&name).is_none());
    assert!(!sched.code_server().is_loaded(&name));
    assert!(sched.acquire_current_dispatch_module(&idx).is_none());
}

fn native_answer<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_small(args, 84).expect("install native answer")
}

static MISSING_WRAPPER_NATIVE_CALLED: AtomicBool = AtomicBool::new(false);

fn missing_wrapper_native_answer<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    MISSING_WRAPPER_NATIVE_CALLED.store(true, Ordering::SeqCst);
    call.return_small(args, 84).expect("install native answer")
}

/// Runtime intercepts are emulator services, not native-backed wrapper calls.
/// A resolvable `code.beam` must not make `code:ensure_loaded/1` autoload that
/// wrapper before DREAM's code-loading intercept has a chance to run.
#[test]
fn runtime_intercept_precedes_unrelated_wrapper_autoload() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipped: mise erlc 29.0.5 not found");
        return;
    };

    let dir = unique_tmpdir("intercept_before_wrapper");
    let sources = [
        (
            "code",
            "-module(code).\n-export([marker/0]).\nmarker() -> wrapper_ran.\n",
        ),
        (
            "intercept_target",
            "-module(intercept_target).\n-export([answer/0]).\nanswer() -> 42.\n",
        ),
        (
            "intercept_driver",
            "-module(intercept_driver).\n-export([run/0]).\n\
             run() -> code:ensure_loaded(intercept_target).\n",
        ),
    ];
    for (name, source) in sources {
        let path = dir.join(format!("{name}.erl"));
        std::fs::write(&path, source).expect("write fixture source");
        let status = std::process::Command::new(&erlc)
            .arg("-o")
            .arg(&dir)
            .arg(&path)
            .status()
            .expect("spawn erlc");
        assert!(status.success(), "erlc failed for {name}");
    }

    let mut sched = sched_with_code_path(&dir);
    let driver_bytes = std::fs::read(dir.join("intercept_driver.beam")).expect("read driver");
    let driver_repr = dreamvm_loader::parse_beam(&driver_bytes).expect("parse driver");
    let driver_module: DreamModule = lower(&driver_repr, &BifTable::new()).expect("lower driver");
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(&mut sched, &entry_pid);

    let EtfTerm::Tuple(parts) = &result else {
        panic!("code:ensure_loaded/1 must return {{module, Module}}, got {result:?}");
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(atom_name(&parts[0]), Some("module"));
    assert_eq!(atom_name(&parts[1]), Some("intercept_target"));
    assert!(
        sched
            .code_server()
            .is_loaded(&erly_symbols::Atom::from_utf8(b"intercept_target").unwrap()),
        "the runtime intercept must load the requested module"
    );
    assert!(
        !sched
            .code_server()
            .is_loaded(&erly_symbols::Atom::from_utf8(b"code").unwrap()),
        "the unrelated wrapper must not load before the runtime intercept"
    );
}

/// A native-backed export must not make its BEAM wrapper optional. The wrapper
/// owns the module load transaction and its `on_load` side effects; the native
/// implementation becomes callable only after that transaction commits.
#[test]
fn native_backed_call_loads_wrapper_and_runs_on_load_first() {
    let dir = unique_tmpdir("native_backed_on_load");
    std::fs::write(
        dir.join("on_load_ok.beam"),
        dreamvm_test_fixtures::fixture_bytes("on_load_ok"),
    )
    .expect("write wrapper beam");

    let mut bif_table = bif_table_with_persistent_term();
    bif_table.extend_entries([BifRegistration {
        module: "on_load_ok",
        function: "answer",
        arity: 0,
        func: native_answer,
        cost_model: BifCostModel::Constant(1),
        cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    bif_table.require_wrapper_module("on_load_ok");
    let mut sched =
        Scheduler::new(AtomTable::default(), bif_table.clone()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.clone());

    let driver_bytes = dreamvm_test_fixtures::fixture_bytes("native_wrapper_call");
    let driver_repr = dreamvm_loader::parse_beam(driver_bytes).expect("parse driver");
    let driver_module: DreamModule = lower(&driver_repr, &bif_table).expect("lower driver");
    assert!(
        driver_module.instructions.iter().any(|instruction| {
            matches!(
                instruction,
                dreamvm_ir::Instruction::CallExt { dest, .. }
                    | dreamvm_ir::Instruction::CallExtOnly { dest, .. }
                    if driver_module.atom(dest.module).is_some_and(|atom| atom.as_str() == "on_load_ok")
                        && driver_module.atom(dest.function).is_some_and(|atom| atom.as_str() == "answer")
                        && dest.bif_ref().is_some()
            )
        }),
        "the regression must exercise a caller lowered directly to BifRef"
    );
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry_pid);
    let EtfTerm::Tuple(parts) = &result else {
        panic!("native wrapper probe must return a tuple, got {result:?}");
    };
    assert_eq!(parts.len(), 4);
    assert_eq!(atom_name(&parts[0]), Some("false"));
    assert_eq!(
        parts[1],
        EtfTerm::SmallInteger(84),
        "the native body must dispatch"
    );
    assert!(
        matches!(&parts[2], EtfTerm::Tuple(loaded) if loaded.len() == 2),
        "code:is_loaded/1 must observe the wrapper after the call: {:?}",
        parts[2]
    );
    assert_eq!(
        atom_name(&parts[3]),
        Some("on_load_ran"),
        "the wrapper's on_load side effect must happen before native dispatch"
    );
}

/// A declared interception is a contract: its wrapper must exist and complete
/// its load transaction before native dispatch. Missing wrapper bytecode must
/// fail with `undef`, not silently turn the intercepted module into a
/// native-only module.
#[test]
fn native_backed_call_fails_loud_when_wrapper_is_missing() {
    MISSING_WRAPPER_NATIVE_CALLED.store(false, Ordering::SeqCst);

    let mut bif_table = bif_table_with_persistent_term();
    bif_table.extend_entries([BifRegistration {
        module: "on_load_ok",
        function: "answer",
        arity: 0,
        func: missing_wrapper_native_answer,
        cost_model: BifCostModel::Constant(1),
        cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    bif_table.require_wrapper_module("on_load_ok");
    let mut sched =
        Scheduler::new(AtomTable::default(), bif_table.clone()).expect("qualified test VM clock");

    let driver_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("native_wrapper_call"))
            .expect("parse driver");
    let driver_module: DreamModule = lower(&driver_repr, &bif_table).expect("lower driver");
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");

    let entry_pid = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: sched.atom_table().intern("run").expect("intern run"),
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let exception = (0..10_000)
        .find_map(|_| match sched.run_one() {
            RunResult::Exception(
                pid,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if pid == entry_pid => Some(exception),
            RunResult::Exception(pid, error) if pid == entry_pid => {
                panic!("entry pid raised an unexpected interpreter error: {error:?}")
            }
            RunResult::Exited(pid, _, value) if pid == entry_pid => {
                panic!("missing wrapper unexpectedly returned {value:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                None
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => None,
        })
        .expect("missing wrapper call must raise within 10,000 slots");

    assert_eq!(
        atom_name(&owned_to_etf(exception.into_parts().2).expect("portable exception reason")),
        Some("undef")
    );
    assert!(
        !MISSING_WRAPPER_NATIVE_CALLED.load(Ordering::SeqCst),
        "native dispatch must remain unreachable when its wrapper is missing"
    );
}

/// Native-only modules go straight through the indexed BIF classification.
/// Poisoning the code-path lock makes any accidental filesystem probe fail the
/// test immediately while leaving the native body usable.
#[test]
fn native_only_call_does_not_probe_the_code_path() {
    let mut bif_table = bif_table_with_persistent_term();
    bif_table.extend_entries([BifRegistration {
        module: "on_load_ok",
        function: "answer",
        arity: 0,
        func: native_answer,
        cost_model: BifCostModel::Constant(1),
        cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    let mut sched =
        Scheduler::new(AtomTable::default(), bif_table.clone()).expect("qualified test VM clock");
    for tag in [
        "native-only-first",
        "native-only-second",
        "native-only-third",
    ] {
        sched.code_path_mut().add_pathz(unique_tmpdir(tag));
    }

    let driver_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("native_wrapper_call"))
            .expect("parse driver");
    let driver_module: DreamModule = lower(&driver_repr, &bif_table).expect("lower driver");
    let driver_module = sched
        .activate_portable_module(Arc::new(driver_module))
        .expect("activate exact driver owner");

    let environment = sched.arc_environment();
    assert!(
        std::thread::spawn(move || {
            let _guard = environment.code_path.write().unwrap();
            panic!("poison code-path lock as a no-probe tripwire");
        })
        .join()
        .is_err()
    );

    let entry_pid = sched.spawn_activated_module(
        driver_module,
        EntryPoint {
            function: sched.atom_table().intern("run").expect("intern run"),
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(&mut sched, &entry_pid);
    let EtfTerm::Tuple(parts) = &result else {
        panic!("native-only probe must return a tuple, got {result:?}");
    };
    assert_eq!(parts.len(), 4);
    assert_eq!(atom_name(&parts[0]), Some("false"));
    assert_eq!(parts[1], EtfTerm::SmallInteger(84));
    assert_eq!(atom_name(&parts[2]), Some("false"));
    assert_eq!(atom_name(&parts[3]), Some("missing"));
}

fn atom_name(value: &EtfTerm) -> Option<&str> {
    match value {
        EtfTerm::Atom(atom) => Some(atom.as_str()),
        _ => None,
    }
}
