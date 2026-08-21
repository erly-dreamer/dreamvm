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
use dreamvm_boot_image::{
    ArchiveSha256, BootImage, BootImageHeader, DecodeLimits, EntryPath, ModuleInput,
    SchemaVersions, SourceIdentity, SourceLocator, SourceRole, VirtualRoot,
};
use dreamvm_code_server::{
    BootImageAdmission, CodePath, EMBEDDED_OTP_ROOT, EmbeddedArchive, prepare_resolved_module,
};
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{
    AtomLowerer, DreamModule, RecordingAtomLowerer, encode_relocatable_module, lower,
};
use dreamvm_loader::RawBeamSha256;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{ReprView, Term};

dreamvm_nif::inventory::submit! {
    dreamvm_nif::imports::BeamImportRegistration {
        module: "on_load_ok",
        function: "required_by_native_import",
        arity: 0,
        inline: false,
    }
}

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn bif_table_with_persistent_term() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries(dreamvm_persistent_term::BIF_REGISTRY.iter().map(|e| {
        dreamvm_error::BifRegistration::manual(
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func,
            e.cost_metadata,
            "dreamvm-persistent-term",
            "dreamvm_persistent_term::dispatch::BIF_REGISTRY",
        )
    }));
    table
}

fn drive_to_exit(sched: &mut Scheduler, entry_pid: &dreamvm_term::Pid) -> Term {
    for _ in 0..10_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry_pid => return value,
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

fn fixture_module(sched: &Scheduler, name: &str) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("parse committed driver fixture");
    lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
        .expect("lower committed driver fixture")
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
    let sched = Scheduler::new(AtomTable::default(), bif_table_with_persistent_term());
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
    let producer_atoms = AtomTable::default();
    let producer_lowerer = TableLowerer(&producer_atoms);
    let recorder = RecordingAtomLowerer::new(&producer_lowerer);
    let module = lower(&repr, &recorder, bifs).unwrap();
    let plan = recorder.plan();
    let payload = encode_relocatable_module(&module, &plan, bifs).unwrap();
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
fn on_load_ok_hook_runs_and_module_is_visible() {
    let dir = unique_tmpdir("on_load_ok");
    let bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    std::fs::write(dir.join("on_load_ok.beam"), bytes).expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("on_load_ok").expect("intern");

    assert!(
        !sched.module_table().contains_key(&module_idx),
        "module must not be in dispatch table before ensure_module_loaded"
    );

    let result = sched.ensure_module_loaded(&module_idx);
    assert!(
        result.is_ok(),
        "ensure_module_loaded must succeed: {result:?}"
    );
    assert!(result.unwrap(), "must report loaded=true");

    assert!(
        sched.module_table().contains_key(&module_idx),
        "module must be in dispatch table after successful on_load"
    );

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table());
    assert!(
        stored.is_some(),
        "persistent_term must contain on_load_ok_key after on_load ran"
    );
    let expected = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ran").expect("atom"));
    assert_eq!(
        stored.unwrap(),
        expected,
        "persistent_term value must be on_load_ran"
    );
}

#[test]
fn accepted_image_executes_on_load_before_the_module_becomes_visible() {
    let bifs = bif_table_with_persistent_term();
    let path = accepted_on_load_image_path(&bifs);
    let name = erly_symbols::Atom::from_utf8(b"on_load_ok").unwrap();
    let resolved = path.resolve_module(&name).unwrap().unwrap();
    let admission_atoms = AtomTable::default();
    let prepared =
        prepare_resolved_module(&name, &resolved, &TableLowerer(&admission_atoms), &bifs).unwrap();
    assert!(matches!(prepared.admission, BootImageAdmission::Accepted));

    let mut sched = Scheduler::new(AtomTable::default(), bifs);
    *sched.code_path_mut() = path;
    let module_idx = sched.atom_table().intern("on_load_ok").unwrap();
    assert!(sched.ensure_module_loaded(&module_idx).unwrap());
    assert!(sched.module_table().contains_key(&module_idx));

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").unwrap());
    let expected = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ran").unwrap());
    assert_eq!(
        dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table()),
        Some(expected)
    );
}

#[test]
fn on_load_fail_rolls_back_module() {
    let dir = unique_tmpdir("on_load_fail");
    let bytes = dreamvm_test_fixtures::fixture_bytes("on_load_fail");
    std::fs::write(dir.join("on_load_fail.beam"), bytes).expect("write on_load_fail.beam");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("on_load_fail").expect("intern");
    let module_name_atom = erly_symbols::Atom::from_utf8(b"on_load_fail").expect("atom");

    let result = sched.ensure_module_loaded(&module_idx);
    assert!(
        result.is_err(),
        "ensure_module_loaded must fail when on_load returns non-ok"
    );

    assert!(
        !sched.module_table().contains_key(&module_idx),
        "module must not be in dispatch table after failed on_load"
    );

    assert!(
        !sched.code_server().is_loaded(&module_name_atom),
        "module must not be loaded in code server after failed on_load rollback"
    );
}

#[test]
fn auto_load_runs_on_load_before_resuming_caller() {
    let dir = unique_tmpdir("autoload_on_load");

    let on_load_bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    std::fs::write(dir.join("on_load_ok.beam"), on_load_bytes).expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);

    let driver_module = fixture_module(&sched, "on_load_driver");
    sched.register_module(Arc::new(driver_module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let on_load_ok_atom = Term::atom_indexed(
        sched
            .atom_table()
            .intern("on_load_ok")
            .expect("intern on_load_ok"),
    );
    let entry_pid = sched.spawn(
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
    assert!(!sched.module_table().contains_key(&module_idx));

    let result = drive_to_exit(&mut sched, &entry_pid);

    assert_eq!(
        result,
        Term::int(42),
        "auto-loaded on_load module must return 42"
    );

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table());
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
    sched.register_module(Arc::new(driver_module.clone()));
    let run = sched.atom_table().intern("run").unwrap();
    let first = sched.spawn(
        driver_module.clone(),
        EntryPoint {
            function: run.clone(),
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let second = sched.spawn(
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
                results.push(value);
                if results.len() == 2 {
                    break;
                }
            }
            RunResult::Drained => sched.park_for_io_public(10),
            _ => {}
        }
    }
    assert_eq!(results, vec![Term::int(42), Term::int(42)]);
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
    primary.register_module(Arc::new(driver_module.clone()));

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
    let first = schedulers[0].spawn(
        driver_module.clone(),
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
    let second = schedulers[1].spawn(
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
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..10_000 {
                match scheduler.run_one() {
                    RunResult::Exited(pid, _, value) if pid == target => {
                        return value == Term::int(42);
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
        }));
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
    sched.register_module(Arc::new(driver_module.clone()));
    let entry_pid = sched.spawn(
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

    let mut raised = false;
    for _ in 0..100 {
        match sched.run_one() {
            RunResult::Exception(pid, _) if pid == entry_pid => {
                raised = true;
                break;
            }
            RunResult::Drained => sched.park_for_io_public(10),
            _ => {}
        }
    }
    assert!(
        raised,
        "the aborted load must resume the caller and raise undef"
    );
    let name = erly_symbols::Atom::from_utf8(b"on_load_fail").unwrap();
    let idx = sched.atom_table().intern("on_load_fail").unwrap();
    assert!(sched.code_server().pending_module(&name).is_none());
    assert!(!sched.code_server().is_loaded(&name));
    assert!(!sched.module_table().contains_key(&idx));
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
    sched.register_module(Arc::new(driver_module.clone()));
    let entry_pid = sched.spawn(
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

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    assert!(
        dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table()).is_none(),
        "a strictly rejected candidate must not run its on_load hook"
    );
    let name = erly_symbols::Atom::from_utf8(b"on_load_ok").unwrap();
    let idx = sched.atom_table().intern("on_load_ok").unwrap();
    assert!(sched.code_server().pending_module(&name).is_none());
    assert!(!sched.code_server().is_loaded(&name));
    assert!(!sched.module_table().contains_key(&idx));
}

fn native_answer(_args: &[Term]) -> NativeOutcome {
    NativeOutcome::Return(Term::int(84))
}

static MISSING_WRAPPER_NATIVE_CALLED: AtomicBool = AtomicBool::new(false);

fn missing_wrapper_native_answer(_args: &[Term]) -> NativeOutcome {
    MISSING_WRAPPER_NATIVE_CALLED.store(true, Ordering::SeqCst);
    NativeOutcome::Return(Term::int(84))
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
    let driver_module: DreamModule = lower(
        &driver_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower driver");
    sched.register_module(Arc::new(driver_module.clone()));

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(&mut sched, &entry_pid);

    let ReprView::Tuple(parts) = result.view() else {
        panic!("code:ensure_loaded/1 must return {{module, Module}}, got {result:?}");
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(
        parts[0].as_atom().map(|a| a.atom().as_str()),
        Some("module")
    );
    assert_eq!(
        parts[1].as_atom().map(|a| a.atom().as_str()),
        Some("intercept_target")
    );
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
    bif_table.extend_entries([dreamvm_error::BifRegistration::manual(
        "on_load_ok",
        "answer",
        0,
        1,
        native_answer as dreamvm_error::BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )]);
    bif_table.require_wrapper_module("on_load_ok");
    let mut sched = Scheduler::new(AtomTable::default(), bif_table.clone());
    sched.code_path_mut().add_pathz(dir.clone());

    let driver_bytes = dreamvm_test_fixtures::fixture_bytes("native_wrapper_call");
    let driver_repr = dreamvm_loader::parse_beam(driver_bytes).expect("parse driver");
    let driver_module: DreamModule =
        lower(&driver_repr, &TableLowerer(sched.atom_table()), &bif_table).expect("lower driver");
    assert!(
        driver_module.instructions.iter().any(|instruction| {
            matches!(
                instruction,
                dreamvm_ir::Instruction::CallExt { dest, .. }
                    | dreamvm_ir::Instruction::CallExtOnly { dest, .. }
                    if dest.module.atom().as_str() == "on_load_ok"
                        && dest.function.atom().as_str() == "answer"
                        && dest.bif_ref().is_some()
            )
        }),
        "the regression must exercise a caller lowered directly to BifRef"
    );
    sched.register_module(Arc::new(driver_module.clone()));

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry_pid);
    let ReprView::Tuple(parts) = result.view() else {
        panic!("native wrapper probe must return a tuple, got {result:?}");
    };
    assert_eq!(parts.len(), 4);
    assert_eq!(
        parts[0].as_atom().map(|atom| atom.atom().as_str()),
        Some("false")
    );
    assert_eq!(parts[1].as_int(), Some(84), "the native body must dispatch");
    assert!(
        matches!(parts[2].view(), ReprView::Tuple(loaded) if loaded.len() == 2),
        "code:is_loaded/1 must observe the wrapper after the call: {}",
        parts[2]
    );
    assert_eq!(
        parts[3].as_atom().map(|atom| atom.atom().as_str()),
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
    bif_table.extend_entries([dreamvm_error::BifRegistration::manual(
        "on_load_ok",
        "answer",
        0,
        1,
        missing_wrapper_native_answer as dreamvm_error::BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )]);
    bif_table.require_wrapper_module("on_load_ok");
    let mut sched = Scheduler::new(AtomTable::default(), bif_table.clone());

    let driver_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("native_wrapper_call"))
            .expect("parse driver");
    let driver_module: DreamModule =
        lower(&driver_repr, &TableLowerer(sched.atom_table()), &bif_table).expect("lower driver");
    sched.register_module(Arc::new(driver_module.clone()));

    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: sched.atom_table().intern("run").expect("intern run"),
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let exception = (0..10_000)
        .find_map(|_| match sched.run_one() {
            RunResult::Exception(pid, dreamvm_sched::InterpError::Exception(exception))
                if pid == entry_pid =>
            {
                Some(exception)
            }
            RunResult::Exception(pid, error) if pid == entry_pid => {
                panic!("entry pid raised an unexpected interpreter error: {error:?}")
            }
            RunResult::Exited(pid, _, value) if pid == entry_pid => {
                panic!("missing wrapper unexpectedly returned {value}")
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
        exception.value.as_atom().map(|atom| atom.atom().as_str()),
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
    bif_table.extend_entries([dreamvm_error::BifRegistration::manual(
        "on_load_ok",
        "answer",
        0,
        1,
        native_answer as dreamvm_error::BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )]);
    let mut sched = Scheduler::new(AtomTable::default(), bif_table.clone());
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
    let driver_module: DreamModule =
        lower(&driver_repr, &TableLowerer(sched.atom_table()), &bif_table).expect("lower driver");
    sched.register_module(Arc::new(driver_module.clone()));

    let environment = sched.arc_environment();
    assert!(
        std::thread::spawn(move || {
            let _guard = environment.code_path.write().unwrap();
            panic!("poison code-path lock as a no-probe tripwire");
        })
        .join()
        .is_err()
    );

    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: sched.atom_table().intern("run").expect("intern run"),
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(&mut sched, &entry_pid);
    let ReprView::Tuple(parts) = result.view() else {
        panic!("native-only probe must return a tuple, got {result:?}");
    };
    assert_eq!(parts.len(), 4);
    assert_eq!(
        parts[0].as_atom().map(|atom| atom.atom().as_str()),
        Some("false")
    );
    assert_eq!(parts[1].as_int(), Some(84));
    assert_eq!(
        parts[2].as_atom().map(|atom| atom.atom().as_str()),
        Some("false")
    );
    assert_eq!(
        parts[3].as_atom().map(|atom| atom.atom().as_str()),
        Some("missing")
    );
}

// ---------------------------------------------------------------------------
// B1: prim_file + prim_buffer on_load short-circuit
//
// DREAM's BIF table natively provides the entire prim_file:* and prim_buffer:*
// surface. These modules' on_load bodies (when present) call erlang:load_nif/2
// to install C NIFs -- a call DREAM does not support. Without the short-circuit,
// the on_load process would crash on the `ok = load_nif(...)` badmatch, rolling
// back the module and making it undef.
//
// The tests below compile synthetic prim_file / prim_buffer modules whose
// on_load returns `not_ok` (simulating the load_nif failure). Without the
// short-circuit the module would be rolled back; with it, the module is
// committed regardless of what the on_load body returns.
//
// Note: OTP 29's real prim_file.beam and prim_buffer.beam do NOT declare
// `-on_load`, so their loaded metadata carries no callback MFA and
// run_on_load_for_module is never called. The guard is exercised here via
// synthetic modules named `prim_file` / `prim_buffer` to cover older OTP
// versions and any downstream BEAM compilers that may add `-on_load`.
// ---------------------------------------------------------------------------

#[test]
fn prim_file_on_load_short_circuit_even_when_body_returns_non_ok() {
    // Compile a synthetic prim_file.beam whose on_load body returns `not_ok`.
    // Without the B1 guard this would roll back the module (on_load returned
    // non-ok); with the guard the module must be committed and visible.
    let erlc = match erlc_path() {
        Some(p) => p,
        None => {
            eprintln!("skipped: mise erlc 29.0.5 not found");
            return;
        }
    };

    let dir = unique_tmpdir("b1_prim_file");

    let src = r#"-module(prim_file).
-export([on_load/0]).
-on_load(on_load/0).
on_load() -> not_ok.
"#;
    let erl = dir.join("prim_file.erl");
    std::fs::write(&erl, src).expect("write prim_file.erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for synthetic prim_file");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("prim_file").expect("intern");

    let result = sched.ensure_module_loaded(&module_idx);

    // The short-circuit fires: on_load body is skipped entirely, module is
    // committed regardless of what the body would have returned.
    assert!(
        result.is_ok(),
        "ensure_module_loaded(prim_file) must succeed with B1 short-circuit: {result:?}"
    );
    assert!(result.unwrap(), "must report loaded=true");
    assert!(
        sched.module_table().contains_key(&module_idx),
        "prim_file must be visible after load -- B1 short-circuit must have fired"
    );
}

#[test]
fn prim_buffer_on_load_short_circuit_even_when_body_returns_non_ok() {
    // Compile a synthetic prim_buffer.beam whose on_load body returns `not_ok`.
    // Without the B1 guard this would roll back the module; with it, the module
    // must be committed and visible.
    let erlc = match erlc_path() {
        Some(p) => p,
        None => {
            eprintln!("skipped: mise erlc 29.0.5 not found");
            return;
        }
    };

    let dir = unique_tmpdir("b1_prim_buffer");

    let src = r#"-module(prim_buffer).
-export([on_load/0]).
-on_load(on_load/0).
on_load() -> not_ok.
"#;
    let erl = dir.join("prim_buffer.erl");
    std::fs::write(&erl, src).expect("write prim_buffer.erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for synthetic prim_buffer");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("prim_buffer").expect("intern");

    let result = sched.ensure_module_loaded(&module_idx);

    assert!(
        result.is_ok(),
        "ensure_module_loaded(prim_buffer) must succeed with B1 short-circuit: {result:?}"
    );
    assert!(result.unwrap(), "must report loaded=true");
    assert!(
        sched.module_table().contains_key(&module_idx),
        "prim_buffer must be visible after load -- B1 short-circuit must have fired"
    );
}
