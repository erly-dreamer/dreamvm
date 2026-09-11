//! v0.5 Phase 2 batch 2: end-to-end proof of the new `erlang:*` runtime
//! interceptions in `dreamvm-interp::dispatch_erlang_runtime_bif`:
//! `erlang:module_loaded/1` and `erlang:system_info/1`.
//!
//! Drives the BIFs from real interpreted Erlang (so the test exercises
//! the full CallExt + CallExtOnly dispatch path, not the function in
//! isolation). Skips cleanly when the `mise`-pinned OTP `erlc` is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{ReprOwned, ReprView, Term};

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn erl_path() -> Option<PathBuf> {
    let erl = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erl")
        .ok()?;
    erl.is_file().then_some(erl)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-phase2b-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// Build a scheduler with `dir` on the code path, lower + register
/// `<caller>.beam` against the scheduler's atom table, spawn `caller:run()`,
/// and drive to completion. Returns the entry pid's exit value.
fn drive_caller(dir: &Path, caller: &str) -> Term {
    drive_caller_with_args(dir, caller, vec![])
}

/// `drive_caller` with spawn arguments: spawns `caller:run(Args...)`.
/// Used by the dynamic-apply fixtures, which take the target module atom
/// (and sometimes an argument list) as runtime values so the compiler
/// cannot constant-fold the dynamic call into a `call_ext`.
fn drive_caller_with_args(dir: &Path, caller: &str, args: Vec<Term>) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args,
        },
        SpawnOpts::default(),
    );
    let mut idle_parks = 0;
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("entry did not reach a terminal state in 2000 slots")
}

/// Run a caller with additional taskless residents that deliberately remain
/// outside the BEAM run lanes. This isolates VM-wide resident scan cost from
/// the scheduling work of running helper processes.
fn drive_caller_with_resident_processes(dir: &Path, caller: &str, extra: usize) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    for _ in 0..extra {
        sched.test_admit_resident(SpawnOpts::default());
    }

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => panic!("entry raised: {err:?}"),
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 2000 slots")
}

fn install_module(
    sched: &mut Scheduler,
    dir: &Path,
    name: &str,
) -> std::sync::Arc<ActivatedExecutionModule> {
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    let bytes = std::fs::read(dir.join(format!("{name}.beam"))).expect("read module .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse module");
    let module = lower(&repr, &BifTable::new()).expect("lower module");
    sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact fixture owner")
}

fn drive_function(
    sched: &mut Scheduler,
    module: std::sync::Arc<ActivatedExecutionModule>,
    function: &str,
) -> Term {
    let function = sched
        .atom_table()
        .intern(function)
        .expect("intern function");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut idle_parks = 0;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => panic!("entry raised: {err:?}"),
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("entry did not reach a terminal state in 5000 slots")
}

fn gc_pair(term: &Term) -> (i64, i64) {
    let ReprView::Tuple(values) = term.view() else {
        panic!("GC statistics must be a tuple, got {term:?}");
    };
    assert_eq!(values.len(), 3);
    let ReprView::Int(gcs) = values[0].view() else {
        panic!("GC count must be an integer");
    };
    let ReprView::Int(words) = values[1].view() else {
        panic!("reclaimed words must be an integer");
    };
    assert!(matches!(values[2].view(), ReprView::Int(0)));
    (gcs, words)
}

/// `drive_caller` that first lowers the scheduler's `+P` process limit to
/// `max_processes`. Used by the process-cap differential test: spawning past
/// the lowered limit must raise `error:system_limit` in the caller, matching
/// OTP's `+P` enforcement (`erl_process.c::create_process`).
fn drive_caller_with_max_processes(dir: &Path, caller: &str, max_processes: u32) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    sched.set_max_processes(max_processes);

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut idle_parks = 0;
    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("entry did not reach a terminal state in 50000 slots")
}

/// Drive real BEAM code on scheduler 1 of an N-worker VM with a shared process
/// limit. The caller is already live when `extra_slots` is added, so its spawn
/// count reveals whether sibling runtime helpers were included in admission.
fn drive_caller_with_shared_process_limit(
    dir: &Path,
    caller: &str,
    workers: usize,
    extra_slots: u32,
) -> (Term, u32) {
    let mut primary = Scheduler::new(AtomTable::default(), BifTable::new());
    primary.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = primary
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let set = SchedulerSet::build_with_home_of(
        primary,
        workers,
        std::sync::Arc::new(|_: &dreamvm_term::Pid| 0),
    );
    let mut schedulers = set.into_schedulers();
    let run_fn = schedulers[0]
        .atom_table()
        .intern("run")
        .expect("intern run");
    let entry = schedulers[0].spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let live_before = schedulers
        .iter()
        .map(|scheduler| scheduler.test_resident_count() as u32)
        .sum::<u32>();
    let limit = live_before + extra_slots;
    schedulers[0].set_max_processes(limit);

    let mut primary = schedulers.remove(0);
    for _ in 0..50_000 {
        match primary.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return (value, limit),
            RunResult::Exception(pid, err) if pid == entry => panic!("entry raised: {err:?}"),
            RunResult::Drained => primary.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 50000 slots")
}

/// `drive_caller` that first sets the runtime total and online scheduler counts
/// to `n` (`+S n`). Used by the multi-scheduler `scheduler_wall_time`
/// differential: at `+S>1` OTP returns one `{Id, Active, Total}` entry per
/// normal scheduler, with `Active=0` for idle ones. This harness drives a
/// single scheduler thread (only scheduler 1 ever records busy time), so it
/// directly exercises the idle-schedulers-report-zero enumeration.
fn drive_caller_with_scheduler_count(dir: &Path, caller: &str, n: u32) -> Term {
    drive_caller_with_scheduler_counts(dir, caller, n, n)
}

/// `drive_caller` with separate total and online scheduler counts (`+S N:M`).
fn drive_caller_with_scheduler_counts(dir: &Path, caller: &str, total: u32, online: u32) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    sched.set_scheduler_counts(total, online);

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut idle_parks = 0;
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("entry did not reach a terminal state in 2000 slots")
}

/// The `erlang` module atom as a spawn argument.
fn erlang_atom() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"erlang").expect("atom"))
}

/// `[process_count]` as a spawn argument.
fn process_count_list() -> Term {
    let key = Term::atom(erly_symbols::Atom::from_utf8(b"process_count").expect("atom"));
    Term::cons(key, Term::nil())
}

/// Collect a proper-list `Term` into a Vec of its elements.
fn collect_list(list: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = list.clone();
    loop {
        match cur.view() {
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                cur = tail.clone();
            }
            ReprView::Nil => break,
            other => panic!("improper list element: {other:?}"),
        }
    }
    out
}

/// Look up an atom `key` in a map `Term` (small `SortedMap` or large HAMT).
fn map_lookup(map: &Term, key: &str) -> Option<Term> {
    let want = Term::atom(erly_symbols::Atom::from_utf8(key.as_bytes()).expect("atom"));
    match map.view() {
        ReprView::Map(sm) => sm.iter().find(|(k, _)| *k == want).map(|(_, v)| v.clone()),
        ReprView::HamtMap(h) => h.get(&want).cloned(),
        other => panic!("expected a map, got {other:?}"),
    }
}

/// `erlang:module_loaded/1` returns `true` for a registered module and
/// `false` for an unknown one. Exercised through the call_ext dispatch
/// path -- the same path the OTP init primLoad loop uses.
#[test]
fn erlang_module_loaded_resolves_through_call_ext() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("module-loaded");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_mod_loaded",
        "-module(erlang_runtime_mod_loaded).\n\
         -export([run/0]).\n\
         run() ->\n\
             Self = erlang:module_loaded(erlang_runtime_mod_loaded),\n\
             None = erlang:module_loaded(nonexistent_module_under_test),\n\
             {Self, None}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_mod_loaded");
    match value.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match (elems[0].view(), elems[1].view()) {
            (ReprView::Atom(a), ReprView::Atom(b)) => {
                assert_eq!(a.atom().as_str(), "true", "loaded module must yield true");
                assert_eq!(
                    b.atom().as_str(),
                    "false",
                    "unknown module must yield false"
                );
            }
            _ => panic!("expected {{atom, atom}}, got {value:?}"),
        },
        _ => panic!("expected 2-tuple, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info/1` over a representative subset of keys: each
/// returns a value of the expected shape. The boot path queries these to
/// pace its kernel-process startup and to print banners.
#[test]
fn erlang_system_info_covers_boot_critical_keys() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("system-info");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_sysinfo",
        "-module(erlang_runtime_sysinfo).\n\
         -export([run/0]).\n\
         run() ->\n\
             OtpRelease = erlang:system_info(otp_release),\n\
             Wordsize = erlang:system_info(wordsize),\n\
             Schedulers = erlang:system_info(schedulers),\n\
             SchedulerId = erlang:system_info(scheduler_id),\n\
             OsType = erlang:system_info(os_type),\n\
             {OtpRelease, Wordsize, Schedulers, SchedulerId, OsType}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_sysinfo");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 5-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 5);

    // otp_release: charlist (value checked in
    // erlang_system_info_otp_release_matches_pinned_otp below)
    match elems[0].view() {
        ReprView::Cons(_, _) => {} // charlist
        ReprView::Nil => panic!("otp_release must be a non-empty charlist"),
        other => panic!("otp_release must be a charlist, got {other:?}"),
    }

    // wordsize: positive small int (4 or 8)
    match elems[1].view() {
        ReprView::Int(n) => assert!(n == 4 || n == 8, "wordsize must be 4 or 8, got {n}"),
        other => panic!("wordsize must be int, got {other:?}"),
    }

    // schedulers: 1 (DREAM is single-scheduler at v0.5)
    match elems[2].view() {
        ReprView::Int(n) => assert_eq!(n, 1, "schedulers must be 1, got {n}"),
        other => panic!("schedulers must be int, got {other:?}"),
    }

    // scheduler_id: 1
    match elems[3].view() {
        ReprView::Int(n) => assert_eq!(n, 1, "scheduler_id must be 1, got {n}"),
        other => panic!("scheduler_id must be int, got {other:?}"),
    }

    // os_type: {unix|nt|..., family}
    match elems[4].view() {
        ReprView::Tuple(t) if t.len() == 2 => match (t[0].view(), t[1].view()) {
            (ReprView::Atom(_), ReprView::Atom(_)) => {}
            _ => panic!("os_type must be {{atom, atom}}, got {value:?}"),
        },
        _ => panic!("os_type must be 2-tuple"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info(otp_release)` returns the major release of the
/// `mise.toml`-pinned OTP ("29"). Pinned-version drift bites here: the
/// value was still "28" one OTP bump later, while `system_version` and
/// `init:script_id/0` already said 29.
#[test]
fn erlang_system_info_otp_release_matches_pinned_otp() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("otp-release");

    compile(
        &erlc,
        &dir,
        "sysinfo_otp_release",
        "-module(sysinfo_otp_release).\n\
         -export([run/0]).\n\
         run() -> erlang:system_info(otp_release).\n",
    );

    let value = drive_caller(&dir, "sysinfo_otp_release");
    let mut chars = Vec::new();
    let mut cur = &value;
    while let ReprView::Cons(pair_h, pair_t) = cur.view() {
        match pair_h.view() {
            ReprView::Int(cp) => chars.push(u8::try_from(cp).expect("ASCII codepoint") as char),
            other => panic!("otp_release charlist element must be an int, got {other:?}"),
        }
        cur = pair_t;
    }
    let release: String = chars.into_iter().collect();
    assert_eq!(
        release, "29",
        "otp_release must match the mise.toml-pinned OTP major"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info(version)` returns the EMULATED ERTS version
/// ("17.0.5" for the pinned OTP 29.0.5), not a DREAM version. Real
/// consumers build paths and tokens from it: `peer:start/1` resolves
/// `$ROOT/erts-VSN/bin/erlexec`, rebar3 computes NIF include dirs,
/// `mix release` stamps `erts-VSN` into releases, mnesia keys dets
/// transfers on it -- and DREAM's own install layout already creates
/// `erts-17.0.5/` symlinks (`xtask/src/install.rs`). DREAM identity
/// lives in `system_info(system_version)` and the boot banner instead
/// (same posture as the `"machine" -> "BEAM"` arm).
#[test]
fn erlang_system_info_version_reports_emulated_erts_version() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("erts-version");

    compile(
        &erlc,
        &dir,
        "sysinfo_erts_version",
        "-module(sysinfo_erts_version).\n\
         -export([run/0]).\n\
         run() -> erlang:system_info(version).\n",
    );

    let value = drive_caller(&dir, "sysinfo_erts_version");
    let mut chars = Vec::new();
    let mut cur = &value;
    while let ReprView::Cons(pair_h, pair_t) = cur.view() {
        match pair_h.view() {
            ReprView::Int(cp) => chars.push(u8::try_from(cp).expect("ASCII codepoint") as char),
            other => panic!("version charlist element must be an int, got {other:?}"),
        }
        cur = pair_t;
    }
    let version: String = chars.into_iter().collect();
    assert_eq!(
        version, "17.0.5",
        "system_info(version) must report the pinned OTP's ERTS version \
         (path construction in peer/rebar3/relx depends on it)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Runtime intercepts through the dynamic-apply dispatch sites
// ---------------------------------------------------------------------------
//
// `erlang:system_info/1` lives in `dispatch_runtime_bif` (the runtime-state
// intercept dispatcher), not in the static or process BIF registries. The
// CallExt path consults it via `try_intercept_runtime_bif`; the dynamic
// sites (the Apply/ApplyLast opcodes, the external-fun call_fun branch,
// the erlang:apply/3 intercept) resolved through the registries + module
// table only, so the call fell through to erlang.beam's
// `nif_error(undefined)` stub (or a doomed autoload) and raised undef.
// erl_eval routes every shell call through apply, so the gap made
// `erlang:system_info(otp_release).` undef in the `dreamvm erl` REPL while
// the same call compiled into a module worked.
//
// The module atom is passed as a RUNTIME ARGUMENT in every fixture: OTP 29
// erlc constant-folds `M = erlang, M:f(...)` (and literal-args
// `erlang:apply/3`) into a direct `call_ext`, which dispatches through the
// already-covered CallExt intercept and proves nothing about the dynamic
// sites. Verified via `erlc -S`: the shapes below emit `{apply,1}`,
// `{apply_last,1,1}`, and `make_fun/3` + `call_fun2` respectively.

/// `Apply` opcode (non-tail): the dynamic call's result feeds an
/// arithmetic op, pinning it in non-tail position. Emits `{apply,1}`.
#[test]
fn system_info_via_apply_opcode() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sysinfo-apply-op");
    compile(
        &erlc,
        &dir,
        "sysinfo_apply_op",
        "-module(sysinfo_apply_op).\n\
         -export([run/1]).\n\
         run(M) ->\n\
             V = M:system_info(process_count),\n\
             V + 0.\n",
    );
    expect_positive_int(
        drive_caller_with_args(&dir, "sysinfo_apply_op", vec![erlang_atom()]),
        "Apply opcode",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `ApplyLast` opcode (tail): a call before the dynamic tail call forces a
/// live Y-frame, so the fixture emits `{apply_last,1,1}` (dealloc 1).
#[test]
fn system_info_via_apply_last_opcode() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sysinfo-applylast");
    compile(
        &erlc,
        &dir,
        "sysinfo_applylast",
        "-module(sysinfo_applylast).\n\
         -export([run/1]).\n\
         run(M) ->\n\
             _ = erlang:phash2(M),\n\
             M:system_info(process_count).\n",
    );
    expect_positive_int(
        drive_caller_with_args(&dir, "sysinfo_applylast", vec![erlang_atom()]),
        "ApplyLast opcode",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `call_fun` external-fun branch: `fun M:system_info/1` with runtime M
/// goes through `erlang:make_fun/3` + `call_fun2`; the closure dispatch
/// resolves the external MFA at call time.
#[test]
fn system_info_via_external_fun_call() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sysinfo-extfun");
    compile(
        &erlc,
        &dir,
        "sysinfo_extfun",
        "-module(sysinfo_extfun).\n\
         -export([run/1]).\n\
         run(M) ->\n\
             F = fun M:system_info/1,\n\
             case F(process_count) of V -> V end.\n",
    );
    expect_positive_int(
        drive_caller_with_args(&dir, "sysinfo_extfun", vec![erlang_atom()]),
        "call_fun (external)",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Assert the exit value is a positive integer (the live process count).
fn expect_positive_int(value: Term, site: &str) {
    match value.view() {
        ReprView::Int(n) if n >= 1 => {}
        other => panic!(
            "{site}: expected positive integer from system_info(process_count), got {other:?}"
        ),
    }
}

/// `erlang:apply/2` intercept (non-tail) over an external fun targeting a
/// runtime-intercept BIF. This is erl_eval's exact path for
/// `apply(fun erlang:system_info/1, [process_count]).` in the REPL --
/// pre-fix it surfaced as `badfun(process_count)` (a corrupted-register
/// re-run after a doomed erlang.beam autoload).
#[test]
fn system_info_via_apply2_intercept_call() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sysinfo-apply2");
    compile(
        &erlc,
        &dir,
        "sysinfo_apply2",
        "-module(sysinfo_apply2).\n\
         -export([run/2]).\n\
         run(M, Args) ->\n\
             F = fun M:system_info/1,\n\
             V = erlang:apply(F, Args),\n\
             V + 0.\n",
    );
    expect_positive_int(
        drive_caller_with_args(
            &dir,
            "sysinfo_apply2",
            vec![erlang_atom(), process_count_list()],
        ),
        "erlang:apply/2 (call)",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/2` intercept (tail form).
#[test]
fn system_info_via_apply2_intercept_tail() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sysinfo-apply2t");
    compile(
        &erlc,
        &dir,
        "sysinfo_apply2t",
        "-module(sysinfo_apply2t).\n\
         -export([run/2]).\n\
         run(M, Args) ->\n\
             F = fun M:system_info/1,\n\
             erlang:apply(F, Args).\n",
    );
    expect_positive_int(
        drive_caller_with_args(
            &dir,
            "sysinfo_apply2t",
            vec![erlang_atom(), process_count_list()],
        ),
        "erlang:apply/2 (tail)",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/2` on an external fun whose module does not exist must
/// raise `undef` (OTP: `{no_such_module_xyz, f, [42], []}` top frame) --
/// NOT `badfun`. Pre-fix, `prepare_apply2_dispatch` splatted the args
/// into x_regs before returning `AutoloadNeeded`; the post-autoload-
/// failure re-run then read x_regs[0] (now the first argument) as the
/// fun and raised `badfun(42)`.
#[test]
fn apply2_missing_module_external_fun_raises_undef_not_badfun() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("apply2-undef");
    compile(
        &erlc,
        &dir,
        "apply2_undef",
        "-module(apply2_undef).\n\
         -export([run/2]).\n\
         run(_M, Args) ->\n\
             F = fun no_such_module_xyz:f/1,\n\
             try erlang:apply(F, Args) of\n\
                 V -> V\n\
             catch\n\
                 error:undef -> undef_caught;\n\
                 error:{badfun, B} -> {badfun_caught, B}\n\
             end.\n",
    );
    let value = drive_caller_with_args(
        &dir,
        "apply2_undef",
        vec![erlang_atom(), process_count_list()],
    );
    match value.view() {
        ReprView::Atom(a) if a.atom().as_str() == "undef_caught" => {}
        other => panic!(
            "apply/2 on a missing-module external fun must raise undef \
             (OTP semantics), got {other:?}"
        ),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info/1` with an unrecognised key raises `badarg` per OTP
/// (`erl_bif_info.c::system_info_1` ends with `BIF_ERROR(BIF_P, BADARG)`).
#[test]
fn erlang_system_info_unknown_key_raises_badarg() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("system-info-unknown");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_sysinfo_unknown",
        "-module(erlang_runtime_sysinfo_unknown).\n\
         -export([run/0]).\n\
         run() ->\n\
             try erlang:system_info(this_key_is_definitely_not_recognised) of\n\
                 V -> {unexpected_value, V}\n\
             catch\n\
                 error:badarg -> caught_badarg\n\
             end.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_sysinfo_unknown");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "caught_badarg",
            "unknown system_info key must raise badarg, got {value:?}"
        ),
        other => panic!("expected caught_badarg atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info(info)` succeeds with the diagnostic binary shape that
/// OTP exposes. The numeric values describe DREAM's runtime rather than ERTS
/// allocator carriers.
#[test]
fn erlang_system_info_info_returns_a_diagnostic_binary() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("system-info-info");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_sysinfo_info",
        "-module(erlang_runtime_sysinfo_info).\n\
         -export([run/0]).\n\
         run() ->\n\
             B = erlang:system_info(info),\n\
             case {is_binary(B),\n\
                   binary:match(B, <<\"=memory\\n\">>),\n\
                   binary:match(B, <<\"=allocated_areas\\n\">>),\n\
                   binary:match(B, <<\"=allocator:sys_alloc\\n\">>)} of\n\
                 {true, {0, _}, {_, _}, {_, _}} -> ok;\n\
                 Other -> {unexpected_info_shape, Other}\n\
             end.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_sysinfo_info");
    match value.view() {
        ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "ok"),
        other => panic!("system_info(info) must return the OTP diagnostic shape, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info/1` new v0.6 keys: `atom_count`, `atom_limit`,
/// `ets_count`, `ets_limit`, `port_count`, `port_limit`, `run_queues`,
/// `min_heap_size`, `fullsweep_after`, `time_warp_mode`, `time_correction`.
/// Each must return a value of the correct shape without raising.
#[test]
fn erlang_system_info_v06_keys_have_correct_shapes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("system-info-v06");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_sysinfo_v06",
        "-module(erlang_runtime_sysinfo_v06).\n\
         -export([run/0]).\n\
         run() ->\n\
             AC = erlang:system_info(atom_count),\n\
             AL = erlang:system_info(atom_limit),\n\
             EC = erlang:system_info(ets_count),\n\
             EL = erlang:system_info(ets_limit),\n\
             PC = erlang:system_info(port_count),\n\
             PL = erlang:system_info(port_limit),\n\
             RQ = erlang:system_info(run_queues),\n\
             MH = erlang:system_info(min_heap_size),\n\
             FS = erlang:system_info(fullsweep_after),\n\
             TW = erlang:system_info(time_warp_mode),\n\
             TC = erlang:system_info(time_correction),\n\
             {AC, AL, EC, EL, PC, PL, RQ, MH, FS, TW, TC}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_sysinfo_v06");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 11-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 11, "expected 11-tuple, got {value:?}");

    // atom_count: non-negative integer
    match elems[0].view() {
        ReprView::Int(n) => assert!(n >= 0, "atom_count must be >= 0, got {n}"),
        other => panic!("atom_count must be int, got {other:?}"),
    }
    // atom_limit: positive integer (>= atom_count)
    match (elems[0].view(), elems[1].view()) {
        (ReprView::Int(count), ReprView::Int(limit)) => {
            assert!(limit > 0, "atom_limit must be > 0");
            assert!(limit >= count, "atom_limit must be >= atom_count");
        }
        _ => panic!("atom_count/atom_limit must be integers"),
    }
    // ets_count: non-negative integer
    match elems[2].view() {
        ReprView::Int(n) => assert!(n >= 0, "ets_count must be >= 0, got {n}"),
        other => panic!("ets_count must be int, got {other:?}"),
    }
    // ets_limit: pinned OTP 29 default
    match elems[3].view() {
        ReprView::Int(n) => assert_eq!(n, 8_192, "ets_limit must match OTP 29"),
        other => panic!("ets_limit must be int, got {other:?}"),
    }
    // port_count: non-negative integer
    match elems[4].view() {
        ReprView::Int(n) => assert!(n >= 0, "port_count must be >= 0, got {n}"),
        other => panic!("port_count must be int, got {other:?}"),
    }
    // port_limit: positive integer
    match elems[5].view() {
        ReprView::Int(n) => assert!(n > 0, "port_limit must be > 0, got {n}"),
        other => panic!("port_limit must be int, got {other:?}"),
    }
    // run_queues: >= 1
    match elems[6].view() {
        ReprView::Int(n) => assert!(n >= 1, "run_queues must be >= 1, got {n}"),
        other => panic!("run_queues must be int, got {other:?}"),
    }
    // min_heap_size: {min_heap_size, 233} (BEAM default H_DEFAULT_SIZE).
    // OTP source: `erl_bif_info.c::system_info_1` `am_min_heap_size` returns
    // `TUPLE2(hp, am_min_heap_size, make_small(H_MIN_SIZE))`.
    match elems[7].view() {
        ReprView::Tuple(pair) if pair.len() == 2 => match (pair[0].view(), pair[1].view()) {
            (ReprView::Atom(k), ReprView::Int(n)) => {
                assert_eq!(k.atom().as_str(), "min_heap_size", "min_heap_size key atom");
                assert_eq!(n, 233, "min_heap_size must be 233 (BEAM default), got {n}");
            }
            _ => panic!("min_heap_size must be {{atom, int}}, got {:?}", elems[7]),
        },
        other => panic!("min_heap_size must be a 2-tuple, got {other:?}"),
    }
    // fullsweep_after: {fullsweep_after, N} with N > 0.
    // OTP source: `erl_bif_info.c::system_info_1` `am_fullsweep_after` returns
    // `TUPLE2(hp, am_fullsweep_after, make_small(val))`.
    match elems[8].view() {
        ReprView::Tuple(pair) if pair.len() == 2 => match (pair[0].view(), pair[1].view()) {
            (ReprView::Atom(k), ReprView::Int(n)) => {
                assert_eq!(
                    k.atom().as_str(),
                    "fullsweep_after",
                    "fullsweep_after key atom"
                );
                assert!(n > 0, "fullsweep_after must be > 0, got {n}");
            }
            _ => panic!("fullsweep_after must be {{atom, int}}, got {:?}", elems[8]),
        },
        other => panic!("fullsweep_after must be a 2-tuple, got {other:?}"),
    }
    // time_warp_mode: multi_time_warp (OTP 29's default;
    // erl_init.c::set_default_time_adj sets ERTS_MULTI_TIME_WARP_MODE on
    // Linux/macOS). Verified vs OTP 29.0.5.
    match elems[9].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "multi_time_warp",
            "time_warp_mode must be multi_time_warp (OTP default)"
        ),
        other => panic!("time_warp_mode must be atom, got {other:?}"),
    }
    // time_correction: boolean atom (true on Linux/macOS where CLOCK_MONOTONIC
    // supports drift correction, false elsewhere).
    // OTP default (erl_init.c::set_default_time_adj): 1 (true) on platforms
    // where erts_check_time_adj_support(1,...) passes; Linux CLOCK_MONOTONIC
    // qualifies. OTP 29.0.5 confirmed: erlang:system_info(time_correction) = true.
    match elems[10].view() {
        ReprView::Atom(a) => {
            let expected = if cfg!(any(target_os = "linux", target_os = "macos")) {
                "true"
            } else {
                "false"
            };
            assert_eq!(
                a.atom().as_str(),
                expected,
                "time_correction must be {expected} on this platform"
            );
        }
        other => panic!("time_correction must be atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Additional `erlang:system_info/1` keys added in v0.6 that are not covered
/// by the boot-critical or counter sets:
///
/// - `min_bin_vheap_size`  -> `{min_bin_vheap_size, N}` (TUPLE2, OTP-compat shape)
/// - `allocated_areas`     -> `[]` (stub; feature not tracked at v0.6)
/// - `lock_counting`       -> `false` atom (not compiled in)
/// - `microstate_accounting` -> `undefined` atom (not enabled)
/// - `dirty_cpu_schedulers`  -> integer >= 1 (mirrors normal sched count)
/// - `dirty_cpu_schedulers_online` -> integer >= 1
/// - `dirty_io_schedulers` -> 10 (OTP fixed default)
/// - `garbage_collection`  -> proplist of four GC-default pairs
///
/// OTP sources:
///   `erl_bif_info.c::system_info_1` `am_min_bin_vheap_size` (TUPLE2),
///   `am_allocated_areas`, `ERTS_IS_ATOM_STR("lock_counting", ...)`,
///   `am_microstate_accounting`, `ERTS_IS_ATOM_STR("dirty_cpu_schedulers", ...)`,
///   `am_garbage_collection`.
#[test]
fn erlang_system_info_extended_v06_keys_have_correct_shapes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("system-info-ext");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_sysinfo_ext",
        "-module(erlang_runtime_sysinfo_ext).\n\
         -export([run/0]).\n\
         run() ->\n\
             MBV = erlang:system_info(min_bin_vheap_size),\n\
             AA  = erlang:system_info(allocated_areas),\n\
             LC  = erlang:system_info(lock_counting),\n\
             MSA = erlang:system_info(microstate_accounting),\n\
             DCS = erlang:system_info(dirty_cpu_schedulers),\n\
             DCSO = erlang:system_info(dirty_cpu_schedulers_online),\n\
             DIS = erlang:system_info(dirty_io_schedulers),\n\
             GC  = erlang:system_info(garbage_collection),\n\
             {MBV, AA, LC, MSA, DCS, DCSO, DIS, GC}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_sysinfo_ext");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 8-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 8, "expected 8-tuple, got {value:?}");

    // min_bin_vheap_size: {min_bin_vheap_size, N} with N > 0.
    // OTP: `TUPLE2(hp, am_min_bin_vheap_size, make_small(BIN_VH_MIN_SIZE))`
    // where `BIN_VH_MIN_SIZE = H_DEFAULT_MIN_BIN_VHEAP_SIZE = 46422`.
    match elems[0].view() {
        ReprView::Tuple(pair) if pair.len() == 2 => match (pair[0].view(), pair[1].view()) {
            (ReprView::Atom(k), ReprView::Int(n)) => {
                assert_eq!(k.atom().as_str(), "min_bin_vheap_size");
                assert!(n > 0, "min_bin_vheap_size value must be > 0, got {n}");
            }
            _ => panic!(
                "min_bin_vheap_size must be {{atom, int}}, got {:?}",
                elems[0]
            ),
        },
        other => panic!("min_bin_vheap_size must be a 2-tuple, got {other:?}"),
    }

    // allocated_areas: [] (empty list -- stub; feature not tracked at v0.6)
    match elems[1].view() {
        ReprView::Nil => {}
        other => panic!("allocated_areas must be [], got {other:?}"),
    }

    // lock_counting: false (not compiled in -- same as a release build of OTP
    // without --enable-lock-count).
    // OTP: `erl_bif_info.c` `ERTS_IS_ATOM_STR("lock_counting", ...)` -> `am_false`.
    match elems[2].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "false",
            "lock_counting must be false, got {}",
            a.atom()
        ),
        other => panic!("lock_counting must be false atom, got {other:?}"),
    }

    // microstate_accounting: undefined (disabled by default).
    // OTP: `erl_bif_info.c` `am_microstate_accounting` -> `am_undefined` when
    // msacc is not enabled.
    match elems[3].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "undefined",
            "microstate_accounting must be undefined"
        ),
        other => panic!("microstate_accounting must be undefined atom, got {other:?}"),
    }

    // dirty_cpu_schedulers: integer >= 1. OTP makes dirty schedulers
    // mandatory (`erl_process.c::erts_init_scheduling` asserts >= 1) and
    // defaults the count to the normal scheduler count. DREAM mirrors the
    // live scheduler count. Verified vs OTP 29.0.5 (returns the sched count).
    // OTP: `erl_bif_info.c` `ERTS_IS_ATOM_STR("dirty_cpu_schedulers", ...)` ->
    // `make_small(dirty_cpu)`.
    match elems[4].view() {
        ReprView::Int(n) => assert!(n >= 1, "dirty_cpu_schedulers must be >= 1, got {n}"),
        other => panic!("dirty_cpu_schedulers must be int, got {other:?}"),
    }

    // dirty_cpu_schedulers_online: integer >= 1 (mirrors the online count).
    match elems[5].view() {
        ReprView::Int(n) => assert!(n >= 1, "dirty_cpu_schedulers_online must be >= 1, got {n}"),
        other => panic!("dirty_cpu_schedulers_online must be int, got {other:?}"),
    }

    // dirty_io_schedulers: 10 (OTP's fixed default, `erl_init.c:867`).
    match elems[6].view() {
        ReprView::Int(n) => assert_eq!(n, 10, "dirty_io_schedulers must be 10, got {n}"),
        other => panic!("dirty_io_schedulers must be int, got {other:?}"),
    }

    // garbage_collection: proplist with 4 keys.
    // OTP: `[{fullsweep_after,N},{min_heap_size,N},{min_bin_vheap_size,N},{max_heap_size,N}]`
    let gc_list = &elems[7];
    let mut cur = gc_list.clone();
    let mut gc_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Tuple(pair) if pair.len() == 2 => {
                        match (pair[0].view(), pair[1].view()) {
                            (ReprView::Atom(k), ReprView::Int(v)) => {
                                assert!(v >= 0, "gc({}) must be >= 0", k.atom());
                                gc_keys.insert(k.atom().as_str().to_string());
                            }
                            _ => panic!(
                                "garbage_collection entry must be {{atom, int}}, got {head:?}"
                            ),
                        }
                    }
                    _ => panic!("garbage_collection entry must be 2-tuple, got {head:?}"),
                }
                cur = tail;
            }
            _ => panic!("garbage_collection must be a proper list"),
        }
    }
    for key in &[
        "fullsweep_after",
        "min_heap_size",
        "min_bin_vheap_size",
        "max_heap_size",
    ] {
        assert!(
            gc_keys.contains(*key),
            "garbage_collection must include key '{key}'"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Build-variant capability queries match OTP's compile-time relationships.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::system_info_1`. The
/// `lock_checking` arm is true only under `ERTS_ENABLE_LOCK_CHECK`; both
/// `debug_compiled` and the `debug` build tags are selected by `DEBUG`.
#[test]
fn erlang_system_info_build_variant_guards_match_pinned_otp() {
    let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("skipping pinned OTP differential: {error}");
            return;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_canonical_beam()
        .expect("build-variant oracle must be C BEAM");
    let erlc = otp.executable("erlc").expect("pinned erlc");
    let erl = otp.executable("erl").expect("pinned erl");
    let dir = unique_tmpdir("system-info-build-variant");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_sysinfo_build",
        "-module(erlang_runtime_sysinfo_build).\n\
         -export([run/0]).\n\
         run() ->\n\
             {erlang:system_info(lock_checking),\n\
              erlang:system_info(debug_compiled),\n\
              erlang:system_info(build_type),\n\
              erlang:system_info(emu_type)}.\n",
    );

    // The pinned OTP installation is the ordinary optimized build. Running the
    // same real BEAM module there pins the reference build's exact capability
    // tuple rather than predicting it from DREAM's implementation.
    let otp = Command::new(&erl)
        .args(["-noshell", "-pa"])
        .arg(&dir)
        .args([
            "-eval",
            "io:format(\"~p\", [erlang_runtime_sysinfo_build:run()]), halt().",
        ])
        .output()
        .expect("spawn pinned OTP build-variant oracle");
    assert!(
        otp.status.success(),
        "OTP build-variant oracle failed:\n{}\n{}",
        String::from_utf8_lossy(&otp.stdout),
        String::from_utf8_lossy(&otp.stderr)
    );
    assert_eq!(otp.stdout, b"{false,false,opt,opt}");

    let value = drive_caller(&dir, "erlang_runtime_sysinfo_build");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4, "expected 4-tuple, got {value:?}");
    let atom = |term: &Term| match term.view() {
        ReprView::Atom(atom) => atom.atom().as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    };

    let expected_build = dreamvm_interp::compiled_emulator_type();
    let expected_debug = if expected_build == "debug" {
        "true"
    } else {
        "false"
    };
    assert_eq!(atom(&elems[0]), "false");
    assert_eq!(atom(&elems[1]), expected_debug);
    assert_eq!(atom(&elems[2]), expected_build);
    assert_eq!(atom(&elems[3]), expected_build);

    // The ordinary release build has the same compile-time capabilities as the
    // pinned reference. Debug tests instead prove OTP's DEBUG relationship.
    if expected_build == "opt" {
        assert_eq!(atom(&elems[0]), "false");
        assert_eq!(atom(&elems[1]), "false");
        assert_eq!(atom(&elems[2]), "opt");
        assert_eq!(atom(&elems[3]), "opt");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:memory/0` returns a proplist of 9 categories, each with a
/// non-negative integer value. The `total` value must be >= `processes`.
#[test]
fn erlang_memory_0_returns_proplist_with_finite_values() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("memory-0");

    // Return `{Mem, length(Mem)}` so we can check both the list shape and its
    // length without depending on `proplists` (not loaded in the bare scheduler).
    compile(
        &erlc,
        &dir,
        "erlang_runtime_memory0",
        "-module(erlang_runtime_memory0).\n\
         -export([run/0]).\n\
         run() ->\n\
             Mem = erlang:memory(),\n\
             {Mem, length(Mem)}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_memory0");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected {{Mem, Len}}");

    // length: 9 entries
    match elems[1].view() {
        ReprView::Int(n) => assert_eq!(n, 9, "memory/0 must return 9-entry proplist, got {n}"),
        other => panic!("length must be int, got {other:?}"),
    }

    // Walk the proplist; collect {Key, Value} pairs and check shapes.
    // Validate that all values are non-negative integers and that
    // total >= processes.
    let mut cur = elems[0].clone();
    let mut mem_map: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Tuple(pair) if pair.len() == 2 => {
                        match (pair[0].view(), pair[1].view()) {
                            (ReprView::Atom(k), ReprView::Int(v)) => {
                                assert!(v >= 0, "memory({}) must be >= 0, got {v}", k.atom());
                                mem_map.insert(k.atom().as_str().to_string(), v);
                            }
                            _ => panic!("memory/0 proplist entry must be {{atom, int}}"),
                        }
                    }
                    _ => panic!("memory/0 proplist entry must be a 2-tuple"),
                }
                cur = tail;
            }
            _ => panic!("memory/0 must return a proper list"),
        }
    }

    // total >= processes
    let total = mem_map.get("total").copied().unwrap_or(0);
    let procs = mem_map.get("processes").copied().unwrap_or(0);
    assert!(
        total >= procs,
        "total ({total}) must be >= processes ({procs})"
    );

    // All nine expected keys must be present.
    for key in &[
        "total",
        "processes",
        "processes_used",
        "system",
        "atom",
        "atom_used",
        "binary",
        "code",
        "ets",
    ] {
        assert!(
            mem_map.contains_key(*key),
            "memory/0 must include key '{key}'"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:memory/1` with a single atom key returns a non-negative integer.
/// With a list of keys returns a proplist of `{Key, Value}` pairs.
#[test]
fn erlang_memory_1_single_and_list_forms() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("memory-1");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_memory1",
        "-module(erlang_runtime_memory1).\n\
         -export([run/0]).\n\
         run() ->\n\
             Total = erlang:memory(total),\n\
             Pairs = erlang:memory([atom, code]),\n\
             BadKey = (catch erlang:memory(not_a_valid_key)),\n\
             Improper = (catch erlang:memory([total | bad_tail])),\n\
             {Total, length(Pairs), BadKey, Improper}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_memory1");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4);

    // Total: non-negative integer
    match elems[0].view() {
        ReprView::Int(n) => assert!(n >= 0, "memory(total) must be >= 0, got {n}"),
        other => panic!("memory(total) must be int, got {other:?}"),
    }
    // Pairs: list of 2 elements for [atom, code]
    match elems[1].view() {
        ReprView::Int(n) => assert_eq!(n, 2, "memory([atom,code]) must have 2 pairs"),
        other => panic!("pairs length must be int, got {other:?}"),
    }
    // BadKey: {'EXIT', {badarg, _}} -- catch of badarg raises {error,badarg}
    // which catch wraps as {'EXIT',{badarg,[...]}}
    match elems[2].view() {
        ReprView::Tuple(t) if t.len() == 2 => match t[0].view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "EXIT",
                "invalid key must raise badarg (wrapped as EXIT)"
            ),
            other => panic!("expected EXIT tuple, got {other:?}"),
        },
        other => panic!("invalid key must produce EXIT tuple, got {other:?}"),
    }

    // OTP's list-shaped clause gathers memory, then its private `memory_1/2`
    // helper raises function_clause when it reaches an improper tail.
    match elems[3].view() {
        ReprView::Tuple(exit) if exit.len() == 2 => {
            assert!(matches!(exit[0].view(), ReprView::Atom(a) if a.atom().as_str() == "EXIT"));
            let ReprView::Tuple(reason) = exit[1].view() else {
                panic!("improper-list EXIT reason must be a tuple")
            };
            assert!(
                matches!(reason.first().map(Term::view), Some(ReprView::Atom(a)) if a.atom().as_str() == "function_clause"),
                "memory([total | bad_tail]) must raise function_clause"
            );
        }
        other => panic!("improper-list catch must be an EXIT tuple, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// DREAM estimates process memory by visiting each local process. The runtime
/// intercept charges that one real scan, without the old scan per category.
#[test]
fn erlang_memory_charges_the_single_process_snapshot() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("memory-reductions");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_memory_reductions",
        "-module(erlang_runtime_memory_reductions).\n\
         -export([run/0]).\n\
         run() ->\n\
             {reductions, Before} = process_info(self(), reductions),\n\
             _ = erlang:memory(),\n\
             {reductions, After} = process_info(self(), reductions),\n\
             After - Before.\n",
    );

    let empty = drive_caller_with_resident_processes(&dir, "erlang_runtime_memory_reductions", 0);
    let full = drive_caller_with_resident_processes(&dir, "erlang_runtime_memory_reductions", 64);
    let (ReprView::Int(empty), ReprView::Int(full)) = (empty.view(), full.view()) else {
        panic!("reduction deltas must be integers: empty={empty:?}, full={full:?}")
    };
    assert!(
        full - empty >= 60,
        "64 additional live processes must contribute one charged visit each: empty={empty}, full={full}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics/1` -- the three keys that unblock eunit timing:
/// `wall_clock`, `runtime`, `reductions`. Each returns `{Total, Delta}` with
/// non-negative integers. A second call shows Total >= first call Total.
#[test]
fn erlang_statistics_wall_clock_runtime_reductions_shapes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_stats",
        "-module(erlang_runtime_stats).\n\
         -export([run/0]).\n\
         run() ->\n\
             WC1 = erlang:statistics(wall_clock),\n\
             RT1 = erlang:statistics(runtime),\n\
             Red1 = erlang:statistics(reductions),\n\
             ExRed1 = erlang:statistics(exact_reductions),\n\
             {WC1, RT1, Red1, ExRed1}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_stats");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4, "expected {{WC, RT, Red, ExRed}}");

    // Helper: assert each is a {non_neg, non_neg} tuple.
    let assert_stats_tuple = |label: &str, t: &Term| match t.view() {
        ReprView::Tuple(pair) if pair.len() == 2 => match (pair[0].view(), pair[1].view()) {
            (ReprView::Int(total), ReprView::Int(delta)) => {
                assert!(total >= 0, "{label} total must be >= 0, got {total}");
                assert!(delta >= 0, "{label} delta must be >= 0, got {delta}");
            }
            _ => panic!("{label} must be {{int, int}}, got {t:?}"),
        },
        _ => panic!("{label} must be a 2-tuple, got {t:?}"),
    };

    assert_stats_tuple("wall_clock", &elems[0]);
    assert_stats_tuple("runtime", &elems[1]);
    assert_stats_tuple("reductions", &elems[2]);
    assert_stats_tuple("exact_reductions", &elems[3]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics/1` other keys: `context_switches`, `garbage_collection`,
/// `io`, `run_queue`, `total_run_queue_lengths`, `scheduler_wall_time`,
/// `microstate_accounting`. Each must return without raising.
#[test]
fn erlang_statistics_other_keys_return_without_raising() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-other");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_stats_other",
        "-module(erlang_runtime_stats_other).\n\
         -export([run/0]).\n\
         run() ->\n\
             CS = erlang:statistics(context_switches),\n\
             GC = erlang:statistics(garbage_collection),\n\
             IO = erlang:statistics(io),\n\
             RQ = erlang:statistics(run_queue),\n\
             TRQ = erlang:statistics(total_run_queue_lengths),\n\
             SWT = erlang:statistics(scheduler_wall_time),\n\
             MSA = erlang:statistics(microstate_accounting),\n\
             BadKey = (catch erlang:statistics(not_a_valid_statistics_key)),\n\
             {CS, GC, IO, RQ, TRQ, SWT, MSA, BadKey}.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_stats_other");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 8-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 8, "expected 8-tuple");

    // context_switches: {N, 0}
    match elems[0].view() {
        ReprView::Tuple(t) if t.len() == 2 => match (t[0].view(), t[1].view()) {
            (ReprView::Int(n), ReprView::Int(zero)) => {
                assert!(n >= 0, "context_switches N must be >= 0");
                assert_eq!(zero, 0, "context_switches trailing must be 0");
            }
            _ => panic!("context_switches must be {{int, 0}}"),
        },
        _ => panic!("context_switches must be 2-tuple, got {:?}", elems[0]),
    }
    // garbage_collection: {N, W, 0}
    match elems[1].view() {
        ReprView::Tuple(t) if t.len() == 3 => match (t[0].view(), t[1].view(), t[2].view()) {
            (ReprView::Int(_), ReprView::Int(_), ReprView::Int(zero)) => {
                assert_eq!(zero, 0, "garbage_collection trailing must be 0");
            }
            _ => panic!("garbage_collection must be {{int, int, 0}}"),
        },
        _ => panic!("garbage_collection must be 3-tuple, got {:?}", elems[1]),
    }
    // io: {{input, N}, {output, N}}
    match elems[2].view() {
        ReprView::Tuple(t) if t.len() == 2 => {}
        _ => panic!("io must be 2-tuple, got {:?}", elems[2]),
    }
    // run_queue: non-negative integer
    match elems[3].view() {
        ReprView::Int(n) => assert!(n >= 0, "run_queue must be >= 0"),
        other => panic!("run_queue must be int, got {other:?}"),
    }
    // total_run_queue_lengths: non-negative integer
    match elems[4].view() {
        ReprView::Int(n) => assert!(n >= 0, "total_run_queue_lengths must be >= 0"),
        other => panic!("total_run_queue_lengths must be int, got {other:?}"),
    }
    // scheduler_wall_time: undefined (disabled by default)
    match elems[5].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "undefined",
            "scheduler_wall_time must be undefined when not enabled"
        ),
        other => panic!("scheduler_wall_time must be undefined atom, got {other:?}"),
    }
    // microstate_accounting: a per-scheduler list even when the flag is off.
    // Unlike scheduler_wall_time (a refcounted opt-in that is `undefined` until
    // enabled), a standard msacc-compiled-in OTP build returns the gathered list
    // whether the flag is on or off (`erl_msacc.c`: GATHER never yields
    // non-value). `undefined` is the not-compiled-in value; returning it broke
    // `msacc:available/0` + `msacc:print/0`.
    match elems[6].view() {
        ReprView::Cons(_, _) => {}
        other => panic!("microstate_accounting must be a per-scheduler list, got {other:?}"),
    }
    // BadKey: EXIT tuple (badarg)
    match elems[7].view() {
        ReprView::Tuple(t) if t.len() == 2 => match t[0].view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "EXIT",
                "unknown statistics key must raise badarg"
            ),
            other => panic!("expected EXIT, got {other:?}"),
        },
        other => panic!("unknown key must produce EXIT tuple, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Microstate accounting (msacc) end-to-end through the interp dispatch path.
///
/// Differential SHAPE oracle (ADR 0008): the time *values* are wall-clock-
/// dependent, so the oracle pins the structure, the state keys, and the
/// enable/disable semantics -- not exact nanosecond counts.
///
/// OTP 29.0.5: on a standard (msacc-compiled-in) build,
/// `erlang:statistics(microstate_accounting)` returns a list of
/// `#{type=>scheduler, id=>Id, counters=>#{...}}` maps whether the flag is on or
/// off -- `erts/emulator/beam/erl_msacc.c` GATHER never yields non-value, so
/// `undefined` is only the *not-compiled-in* value. (This is unlike
/// `scheduler_wall_time`, a refcounted opt-in that is `undefined` until
/// enabled.) `erlang:system_flag(microstate_accounting, true|false|reset)`
/// toggles accumulation and returns the prior enabled boolean; while off the
/// counters are frozen (disable does not clear them).
///
/// DREAM accounts the faithful subset (`aux`, `emulator`, `gc`, `other`,
/// `sleep`); `check_io` / `port` are omitted (no DREAM thread analogue), which
/// the stock `msacc` library tolerates (it folds over whatever counter keys are
/// present). See `dreamvm_bif_erlang::msacc`.
#[test]
fn erlang_microstate_accounting_enable_gather_disable() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("msacc");

    compile(
        &erlc,
        &dir,
        "erlang_runtime_msacc",
        "-module(erlang_runtime_msacc).\n\
         -export([run/0]).\n\
         run() ->\n\
             Disabled = erlang:statistics(microstate_accounting),\n\
             Prior = erlang:system_flag(microstate_accounting, true),\n\
             _ = burn(50000, 0),\n\
             Enabled = erlang:statistics(microstate_accounting),\n\
             WasEnabled = erlang:system_flag(microstate_accounting, false),\n\
             OffAgain = erlang:statistics(microstate_accounting),\n\
             {Disabled, Prior, Enabled, WasEnabled, OffAgain}.\n\
         burn(0, Acc) -> Acc;\n\
         burn(N, Acc) -> burn(N - 1, Acc + N).\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_msacc");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 5-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 5, "expected 5-tuple");

    // 1. Before enabling -> already a per-scheduler list (msacc is compiled in;
    //    `undefined` is the not-compiled-in value). Counters read zero since
    //    nothing has accumulated yet.
    match elems[0].view() {
        ReprView::Cons(_, _) => {}
        other => panic!(
            "msacc statistics must be a per-scheduler list even before enabling, got {other:?}"
        ),
    }
    // 2. system_flag(.., true) returns the prior enabled boolean (false).
    match elems[1].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "false",
            "prior msacc state must be false"
        ),
        other => panic!("system_flag prior must be a boolean atom, got {other:?}"),
    }
    // 3. Enabled -> a non-empty list of #{type, id, counters} maps.
    let entries = collect_list(&elems[2]);
    assert!(
        !entries.is_empty(),
        "enabled msacc must report at least one scheduler entry, got {:?}",
        elems[2]
    );
    for entry in &entries {
        let ty = map_lookup(entry, "type").expect("type key");
        assert!(
            matches!(ty.view(), ReprView::Atom(a) if a.atom().as_str() == "scheduler"),
            "type must be the atom scheduler, got {ty:?}"
        );
        let id = map_lookup(entry, "id").expect("id key");
        assert!(
            matches!(id.view(), ReprView::Int(n) if n >= 1),
            "id must be a positive scheduler integer, got {id:?}"
        );
        let counters = map_lookup(entry, "counters").expect("counters key");
        // The accounted state keys are present and integer-valued.
        for state in ["aux", "emulator", "gc", "other", "sleep"] {
            let v = map_lookup(&counters, state)
                .unwrap_or_else(|| panic!("counters missing state {state}"));
            assert!(
                matches!(v.view(), ReprView::Int(n) if n >= 0),
                "counter {state} must be a non-negative integer, got {v:?}"
            );
        }
        // Omitted states are absent (faithful subset, not fabricated).
        assert!(
            map_lookup(&counters, "check_io").is_none(),
            "check_io must be omitted (no DREAM poll-thread analogue)"
        );
        assert!(
            map_lookup(&counters, "port").is_none(),
            "port must be omitted (no DREAM port-thread analogue)"
        );
    }
    // The enabled gather must show some emulator time accumulated by `burn`.
    let total_emulator: i64 = entries
        .iter()
        .map(|e| {
            let counters = map_lookup(e, "counters").expect("counters");
            match map_lookup(&counters, "emulator") {
                Some(t) => match t.view() {
                    ReprView::Int(n) => n,
                    _ => 0,
                },
                None => 0,
            }
        })
        .sum();
    assert!(
        total_emulator > 0,
        "enabled msacc must accumulate non-zero emulator time after a workload"
    );
    // 4. system_flag(.., false) returns the prior enabled boolean (true).
    match elems[3].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "true",
            "prior state must be true after enabling"
        ),
        other => panic!("system_flag prior must be a boolean atom, got {other:?}"),
    }
    // 5. After disabling -> still a per-scheduler list (disable freezes rather
    //    than clears the counters), never `undefined`.
    match elems[4].view() {
        ReprView::Cons(_, _) => {}
        other => panic!("msacc statistics must be a list after disabling, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// statistics/1 parity sweep -- missing keys (v0.6 task)
// OTP spec: `erts/preloaded/src/erlang.erl` lines 9372-9430.
// ---------------------------------------------------------------------------

/// `erlang:statistics(active_tasks)` and `erlang:statistics(active_tasks_all)`
/// must return a **list** `[non_neg_integer()]`, one entry per scheduler.
///
/// OTP spec: `statistics(active_tasks) -> [ActiveTasks]` (line 9372).
/// Single scheduler: the list has exactly one element.
///
/// This was a shape bug: the previous implementation grouped `active_tasks` with
/// `total_active_tasks` and returned a bare integer -- wrong type.
#[test]
fn erlang_statistics_active_tasks_returns_list() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-active-tasks");

    compile(
        &erlc,
        &dir,
        "erlang_stats_active_tasks",
        "-module(erlang_stats_active_tasks).\n\
         -export([run/0]).\n\
         run() ->\n\
             AT  = erlang:statistics(active_tasks),\n\
             ATA = erlang:statistics(active_tasks_all),\n\
             {AT, ATA}.\n",
    );

    let value = drive_caller(&dir, "erlang_stats_active_tasks");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);

    // Both keys must return a list, not a bare integer.
    for (label, term) in [("active_tasks", &elems[0]), ("active_tasks_all", &elems[1])] {
        // Unwrap a proper list and assert each element is a non-negative integer.
        let mut cur = term;
        let mut count = 0;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(pair_h, pair_t) => {
                    match pair_h.view() {
                        ReprView::Int(n) => assert!(n >= 0, "{label}[{count}] must be >= 0"),
                        other => panic!("{label}[{count}] must be int, got {other:?}"),
                    }
                    count += 1;
                    cur = pair_t;
                }
                other => panic!("{label} must be a proper list, got {other:?}"),
            }
        }
        assert!(count >= 1, "{label} list must have at least one element");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics(total_active_tasks)` and
/// `erlang:statistics(total_active_tasks_all)` must return a scalar
/// non-negative integer (not a list).
///
/// OTP spec: `statistics(total_active_tasks) -> non_neg_integer()` (line 9419).
/// Distinct from `active_tasks` which is a per-scheduler list.
#[test]
fn erlang_statistics_total_active_tasks_returns_integer() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-total-active");

    compile(
        &erlc,
        &dir,
        "erlang_stats_total_active",
        "-module(erlang_stats_total_active).\n\
         -export([run/0]).\n\
         run() ->\n\
             TAT  = erlang:statistics(total_active_tasks),\n\
             TATA = erlang:statistics(total_active_tasks_all),\n\
             {TAT, TATA}.\n",
    );

    let value = drive_caller(&dir, "erlang_stats_total_active");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);

    for (label, term) in [
        ("total_active_tasks", &elems[0]),
        ("total_active_tasks_all", &elems[1]),
    ] {
        match term.view() {
            ReprView::Int(n) => assert!(n >= 0, "{label} must be >= 0, got {n}"),
            other => panic!("{label} must be a scalar int, got {other:?}"),
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics(run_queue_lengths)` and
/// `erlang:statistics(run_queue_lengths_all)` must return a list.
///
/// OTP spec: `statistics(run_queue_lengths) -> [non_neg_integer()]` (line 9404).
/// `statistics(run_queue_lengths_all) -> [non_neg_integer()]` (line 9406).
#[test]
fn erlang_statistics_run_queue_lengths_returns_list() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-rql");

    compile(
        &erlc,
        &dir,
        "erlang_stats_rql",
        "-module(erlang_stats_rql).\n\
         -export([run/0]).\n\
         run() ->\n\
             RQL  = erlang:statistics(run_queue_lengths),\n\
             RQLA = erlang:statistics(run_queue_lengths_all),\n\
             {RQL, RQLA}.\n",
    );

    let value = drive_caller(&dir, "erlang_stats_rql");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);

    for (label, term) in [
        ("run_queue_lengths", &elems[0]),
        ("run_queue_lengths_all", &elems[1]),
    ] {
        let mut cur = term;
        let mut count = 0;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(pair_h, pair_t) => {
                    match pair_h.view() {
                        ReprView::Int(n) => assert!(n >= 0, "{label}[{count}] must be >= 0"),
                        other => panic!("{label}[{count}] must be int, got {other:?}"),
                    }
                    count += 1;
                    cur = pair_t;
                }
                other => panic!("{label} must be a proper list, got {other:?}"),
            }
        }
        assert!(count >= 1, "{label} list must have at least one element");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics(total_run_queue_lengths_all)` must return a scalar
/// non-negative integer.
///
/// OTP spec: `statistics(total_run_queue_lengths_all) -> non_neg_integer()`
/// (line 9425). Symmetric to `total_run_queue_lengths`; both already tested
/// in the "other keys" test but `_all` variant is not covered there.
#[test]
fn erlang_statistics_total_run_queue_lengths_all_returns_integer() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-trql-all");

    compile(
        &erlc,
        &dir,
        "erlang_stats_trql_all",
        "-module(erlang_stats_trql_all).\n\
         -export([run/0]).\n\
         run() ->\n\
             TRQL  = erlang:statistics(total_run_queue_lengths),\n\
             TRQLA = erlang:statistics(total_run_queue_lengths_all),\n\
             {TRQL, TRQLA}.\n",
    );

    let value = drive_caller(&dir, "erlang_stats_trql_all");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);

    for (label, term) in [
        ("total_run_queue_lengths", &elems[0]),
        ("total_run_queue_lengths_all", &elems[1]),
    ] {
        match term.view() {
            ReprView::Int(n) => assert!(n >= 0, "{label} must be >= 0, got {n}"),
            other => panic!("{label} must be a scalar int, got {other:?}"),
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics(runtime)` returns `{Total, Delta}` where Total is
/// non-decreasing across successive calls.
///
/// Exercises the monotonicity guarantee: each call's Total must be >= the
/// previous call's Total, and Delta must be >= 0.
///
/// OTP spec: `statistics(runtime) -> {Total, SinceLastCall}` (line 9408).
#[test]
fn erlang_statistics_runtime_is_monotonic() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-runtime-mono");

    compile(
        &erlc,
        &dir,
        "erlang_stats_runtime_mono",
        "-module(erlang_stats_runtime_mono).\n\
         -export([run/0]).\n\
         run() ->\n\
             RT1 = erlang:statistics(runtime),\n\
             RT2 = erlang:statistics(runtime),\n\
             {RT1, RT2}.\n",
    );

    let value = drive_caller(&dir, "erlang_stats_runtime_mono");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);

    let extract_pair = |label: &str, t: &Term| -> (i64, i64) {
        match t.view() {
            ReprView::Tuple(pair) if pair.len() == 2 => match (pair[0].view(), pair[1].view()) {
                (ReprView::Int(total), ReprView::Int(delta)) => (total, delta),
                _ => panic!("{label} must be {{int, int}}"),
            },
            _ => panic!("{label} must be a 2-tuple"),
        }
    };

    let (t1, d1) = extract_pair("runtime first call", &elems[0]);
    let (t2, d2) = extract_pair("runtime second call", &elems[1]);

    assert!(t1 >= 0, "runtime Total_1 must be >= 0, got {t1}");
    assert!(d1 >= 0, "runtime Delta_1 must be >= 0, got {d1}");
    assert!(
        t2 >= t1,
        "runtime Total must be non-decreasing: {t1} -> {t2}"
    );
    assert!(d2 >= 0, "runtime Delta_2 must be >= 0, got {d2}");

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// #res-3: erlang:system_info(dist_buf_busy_limit) (#res-3)
// ---------------------------------------------------------------------------

/// `erlang:system_info(dist_buf_busy_limit)` returns an integer (bytes).
///
/// OTP source: `erl_bif_info.c::system_info_1` `am_dist_buf_busy_limit`;
/// default is `ERTS_DE_BUSY_LIMIT = 1024 * 1024` (`dist.h:213`).
///
/// This exercises the full `system_info` dispatch path from BEAM bytecode.
#[test]
fn system_info_dist_buf_busy_limit_returns_integer() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("dist-buf-busy-limit");

    compile(
        &erlc,
        &dir,
        "erlang_dbbl",
        "-module(erlang_dbbl).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:system_info(dist_buf_busy_limit).\n",
    );

    let value = drive_caller(&dir, "erlang_dbbl");
    match value.view() {
        // Must be a positive integer (bytes). OTP default: 1 048 576.
        ReprView::Int(n) => assert!(
            n > 0,
            "dist_buf_busy_limit must be a positive integer, got {n}"
        ),
        other => panic!("dist_buf_busy_limit must return an integer, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info(dist_buf_busy_limit)` returns the default OTP value
/// (1 048 576 bytes = 1 MB) when `+zdbbl` is not set.
#[test]
fn system_info_dist_buf_busy_limit_default_is_otp_default() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("dist-buf-busy-limit-default");

    compile(
        &erlc,
        &dir,
        "erlang_dbbl_default",
        "-module(erlang_dbbl_default).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:system_info(dist_buf_busy_limit).\n",
    );

    let value = drive_caller(&dir, "erlang_dbbl_default");
    match value.view() {
        // OTP default: ERTS_DE_BUSY_LIMIT = 1024*1024 = 1 048 576 bytes.
        ReprView::Int(n) => assert_eq!(
            n, 1_048_576,
            "dist_buf_busy_limit default must be 1 048 576 (OTP ERTS_DE_BUSY_LIMIT)"
        ),
        other => panic!("dist_buf_busy_limit must return an integer, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// #sys-1 / #sys-2: erlang:system_flag/2 VM-wide spawn defaults
// ---------------------------------------------------------------------------

/// `erlang:system_flag(fullsweep_after, N)` returns the previous value and
/// the subsequent `erlang:system_info(fullsweep_after)` reflects the new one.
///
/// OTP source: `bif.c::system_flag_2` `am_fullsweep_after` arm.
#[test]
fn system_flag_fullsweep_after_round_trips_and_system_info_reflects_it() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-fsa");

    // OTP: `system_info(fullsweep_after)` returns `{fullsweep_after, N}`.
    // Destructure in BEAM so the raw integer is what the tuple carries.
    compile(
        &erlc,
        &dir,
        "sys_flag_fullsweep",
        "-module(sys_flag_fullsweep).\n\
         -export([run/0]).\n\
         run() ->\n\
             OldFsa = erlang:system_flag(fullsweep_after, 99),\n\
             {fullsweep_after, NewFsa} = erlang:system_info(fullsweep_after),\n\
             erlang:system_flag(fullsweep_after, OldFsa),\n\
             {OldFsa, NewFsa}.\n",
    );

    let value = drive_caller(&dir, "sys_flag_fullsweep");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);
    let ReprView::Int(old_fsa) = elems[0].view() else {
        panic!("old fullsweep_after must be int, got {:?}", elems[0]);
    };
    assert!(old_fsa >= 0, "old fullsweep_after must be non-negative");
    let ReprView::Int(new_fsa) = elems[1].view() else {
        panic!("new fullsweep_after must be int, got {:?}", elems[1]);
    };
    assert_eq!(
        new_fsa, 99,
        "system_info(fullsweep_after) must reflect 99, got {new_fsa}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_flag(min_heap_size, N)` returns the previous value and
/// `system_info(min_heap_size)` reflects the new value.
///
/// OTP source: `bif.c::system_flag_2` `am_min_heap_size` arm.
#[test]
fn system_flag_min_heap_size_round_trips_and_system_info_reflects_it() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-mhs");

    // OTP: `system_info(min_heap_size)` returns `{min_heap_size, N}`.
    // Destructure in BEAM so the raw integer is what the tuple carries.
    compile(
        &erlc,
        &dir,
        "sys_flag_min_heap",
        "-module(sys_flag_min_heap).\n\
         -export([run/0]).\n\
         run() ->\n\
             OldMhs = erlang:system_flag(min_heap_size, 512),\n\
             {min_heap_size, NewMhs} = erlang:system_info(min_heap_size),\n\
             erlang:system_flag(min_heap_size, OldMhs),\n\
             {OldMhs, NewMhs}.\n",
    );

    let value = drive_caller(&dir, "sys_flag_min_heap");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);
    let ReprView::Int(old_mhs) = elems[0].view() else {
        panic!("old min_heap_size must be int, got {:?}", elems[0]);
    };
    assert!(old_mhs >= 0, "old min_heap_size must be non-negative");
    let ReprView::Int(new_mhs) = elems[1].view() else {
        panic!("new min_heap_size must be int, got {:?}", elems[1]);
    };
    assert_eq!(
        new_mhs, 512,
        "system_info(min_heap_size) must reflect 512, got {new_mhs}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `system_info(garbage_collection)` reports the current max-heap default,
/// not a hardcoded zero.
///
/// OTP 29.0.5 after `system_flag(max_heap_size, 10000)` returns a list headed
/// by `{max_heap_size,10000}`.
#[test]
fn system_flag_max_heap_size_updates_garbage_collection_info() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-max-heap-gc-info");

    compile(
        &erlc,
        &dir,
        "sys_flag_max_heap_gc_info",
        "-module(sys_flag_max_heap_gc_info).\n\
         -export([run/0]).\n\
         run() ->\n\
             Old = erlang:system_flag(max_heap_size, 10000),\n\
             {max_heap_size, New} = lists:keyfind(max_heap_size, 1,\n\
                                                  erlang:system_info(garbage_collection)),\n\
             erlang:system_flag(max_heap_size, Old),\n\
             {maps:get(size, Old), New}.\n",
    );

    let value = drive_caller(&dir, "sys_flag_max_heap_gc_info");
    let ReprView::Tuple(pair) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(pair[0], Term::from(0_i64));
    assert_eq!(pair[1], Term::from(10_000_i64));

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_flag(backtrace_depth, N)` returns the previous value;
/// reading back via a second `system_flag/2` returns the value just set.
/// `system_info(backtrace_depth)` is NOT a valid OTP key (raises badarg) --
/// `backtrace_depth` is a system_FLAG, not a system_info key.
///
/// OTP source: `bif.c::system_flag_2` `am_backtrace_depth` arm.
#[test]
fn system_flag_backtrace_depth_round_trips_and_system_info_reflects_it() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-btd");

    // `backtrace_depth` is read back via a SECOND `system_flag/2` (which
    // returns the current value while restoring the old), NOT via
    // `system_info(backtrace_depth)` -- that is NOT a valid OTP system_info
    // key and raises badarg on OTP 29.0.5 (confirmed live; pinned in the
    // dreamvm-interp key-shape tests). `backtrace_depth` is a system_FLAG.
    compile(
        &erlc,
        &dir,
        "sys_flag_backtrace",
        "-module(sys_flag_backtrace).\n\
         -export([run/0]).\n\
         run() ->\n\
             OldBtd = erlang:system_flag(backtrace_depth, 16),\n\
             ReadBack = erlang:system_flag(backtrace_depth, OldBtd),\n\
             {OldBtd, ReadBack}.\n",
    );

    let value = drive_caller(&dir, "sys_flag_backtrace");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);
    let ReprView::Int(old_btd) = elems[0].view() else {
        panic!("old backtrace_depth must be int, got {:?}", elems[0]);
    };
    assert!(old_btd >= 0, "old backtrace_depth must be non-negative");
    let ReprView::Int(read_back) = elems[1].view() else {
        panic!("read-back backtrace_depth must be int, got {:?}", elems[1]);
    };
    assert_eq!(
        read_back, 16,
        "system_flag(backtrace_depth) round-trip must read back 16, got {read_back}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_flag(multi_scheduling, block)` returns `blocked` on a
/// single-scheduler node. Other values return the correct OTP atoms.
///
/// OTP source: `bif.c::system_flag_2` `am_multi_scheduling` arm.
#[test]
fn system_flag_multi_scheduling_stub_returns_correct_atoms() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-ms");

    compile(
        &erlc,
        &dir,
        "sys_flag_multi_sched",
        "-module(sys_flag_multi_sched).\n\
         -export([run/0]).\n\
         run() ->\n\
             Blocked = erlang:system_flag(multi_scheduling, block),\n\
             Enabled = erlang:system_flag(multi_scheduling, unblock),\n\
             BlockedNorm = erlang:system_flag(multi_scheduling, block_normal),\n\
             EnabledNorm = erlang:system_flag(multi_scheduling, unblock_normal),\n\
             {Blocked, Enabled, BlockedNorm, EnabledNorm}.\n",
    );

    let value = drive_caller(&dir, "sys_flag_multi_sched");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4);
    let atom_str = |t: &Term| match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    };
    assert_eq!(atom_str(&elems[0]), "blocked");
    assert_eq!(atom_str(&elems[1]), "enabled");
    assert_eq!(atom_str(&elems[2]), "blocked_normal");
    assert_eq!(atom_str(&elems[3]), "enabled");

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_flag(dirty_cpu_schedulers_online, N)` matches OTP's
/// validation, previous-value return, live readback, and per-VM ownership.
/// The observable count is compatibility state; DREAM still has no separate
/// dirty-CPU execution pool.
///
/// OTP source: `bif.c::system_flag_2` `am_dirty_cpu_schedulers_online` arm and
/// `erl_process.c::erts_set_schedulers_online(..., dirty_only = 1)`.
#[test]
fn system_flag_dirty_cpu_schedulers_online_differential_and_vm_isolation() {
    let Some(erl) = erl_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-dcso");
    std::fs::write(
        dir.join("dirty_cpu_schedulers_online.beam"),
        dreamvm_test_fixtures::fixture_bytes("dirty_cpu_schedulers_online"),
    )
    .expect("write committed dirty-scheduler fixture");

    // Run the exact same real BEAM module on the pinned C runtime with an
    // explicit four-normal/four-dirty topology. The result is already ETF so
    // the comparison includes every error and return shape without formatting.
    let oracle_path = dir.join("dirty_cpu_oracle.etf");
    let eval = format!(
        "ok = file:write_file(\"{}\", dirty_cpu_schedulers_online:run()), halt().",
        oracle_path.display()
    );
    let otp = Command::new(&erl)
        .args(["+S", "4:4", "+SDcpu", "4:4", "-noshell", "-pa"])
        .arg(&dir)
        .args(["-eval", &eval])
        .output()
        .expect("spawn pinned OTP dirty-scheduler oracle");
    assert!(
        otp.status.success(),
        "OTP dirty-scheduler oracle failed:\n{}\n{}",
        String::from_utf8_lossy(&otp.stdout),
        String::from_utf8_lossy(&otp.stderr)
    );
    let oracle = std::fs::read(&oracle_path).expect("read dirty-scheduler oracle ETF");

    let value = drive_caller_with_scheduler_count(&dir, "dirty_cpu_schedulers_online", 4);
    let ReprView::Binary(dream) = value.view() else {
        panic!("expected ETF binary, got {value:?}");
    };
    assert_eq!(dream, oracle.as_slice());

    // Two co-resident DREAM VMs begin from the same configured count, but a
    // mutation reached through real BEAM code in one does not leak to the
    // other. Sibling schedulers within either VM share that VM's registry.
    let mut vm_a = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut vm_b = Scheduler::new(AtomTable::default(), BifTable::new());
    vm_b.set_scheduler_count(4);
    let module_a = install_module(&mut vm_a, &dir, "dirty_cpu_schedulers_online");
    let module_b = install_module(&mut vm_b, &dir, "dirty_cpu_schedulers_online");
    let mut siblings = SchedulerSet::build_siblings_for(&mut vm_a, 4);
    let mut vm_a_sibling = siblings.remove(0);

    assert_eq!(
        drive_function(&mut vm_a, module_a.clone(), "read"),
        Term::int(4)
    );
    assert_eq!(
        drive_function(&mut vm_b, module_b.clone(), "read"),
        Term::int(4)
    );
    assert_eq!(
        drive_function(&mut vm_a, module_a.clone(), "set_two"),
        Term::int(4)
    );
    assert_eq!(
        drive_function(&mut vm_a_sibling, module_a, "read"),
        Term::int(2)
    );
    assert_eq!(drive_function(&mut vm_b, module_b, "read"), Term::int(4));

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_flag(schedulers_online, N)` end-to-end contract:
/// (a) returns the PRIOR online count as a positive integer;
/// (b) `erlang:system_info(schedulers_online)` is consistent after the call;
/// (c) N = 0 raises badarg; (d) N = 2 raises badarg on DREAM (single-scheduler).
///
/// OTP 29.0.5 (on +S 1:1 probe):
///   schedulers = 1, schedulers_online = 1
///   system_flag(schedulers_online, 1) => 1  (prior = 1)
///   system_info(schedulers_online) after set => 1  (consistent)
///   system_flag(schedulers_online, 0) => badarg
///   system_flag(schedulers_online, 2) => badarg  (exceeds schedulers)
///
/// OTP source: erts/emulator/beam/bif.c::system_flag_2 `am_schedulers_online`;
/// erl_process.c::erts_set_schedulers_online bounds check (EINVAL -> badarg).
#[test]
fn system_flag_schedulers_online_prior_value_and_system_info_consistency() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-so");

    // The fixture sets schedulers_online to 1 (the only valid value for DREAM's
    // single-scheduler substrate), reads the prior via the return value, and reads
    // back via system_info. It also probes the badarg paths for 0 and 2, trapping
    // the exceptions so the process does not crash.
    compile(
        &erlc,
        &dir,
        "sys_flag_schedulers_online",
        "-module(sys_flag_schedulers_online).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% Call system_flag(schedulers_online, 1) and capture the prior.\n\
             Prior = erlang:system_flag(schedulers_online, 1),\n\
             %% system_info(schedulers_online) must be consistent.\n\
             AfterInfo = erlang:system_info(schedulers_online),\n\
             %% Probe N=0: must raise badarg.\n\
             Zero = (catch erlang:system_flag(schedulers_online, 0)),\n\
             %% Probe N=2: must raise badarg (exceeds single-scheduler count).\n\
             Two = (catch erlang:system_flag(schedulers_online, 2)),\n\
             {Prior, AfterInfo, Zero, Two}.\n",
    );

    let value = drive_caller(&dir, "sys_flag_schedulers_online");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4);

    // Prior: positive integer (OTP returns the previous online count).
    let ReprView::Int(prior) = elems[0].view() else {
        panic!(
            "system_flag(schedulers_online, 1) must return a positive integer prior value; \
             got {:?}",
            elems[0]
        );
    };
    assert!(
        prior >= 1,
        "system_flag(schedulers_online, 1) prior must be >= 1 (OTP: previous online count); \
         got {prior}"
    );

    // AfterInfo: system_info(schedulers_online) must be a positive integer.
    let ReprView::Int(after_info) = elems[1].view() else {
        panic!(
            "system_info(schedulers_online) after system_flag must return a positive integer; \
             got {:?}",
            elems[1]
        );
    };
    assert!(
        after_info >= 1,
        "system_info(schedulers_online) after set must be >= 1; got {after_info}"
    );
    // Consistency: system_info must reflect the new value (1 on DREAM).
    // OTP: after system_flag(schedulers_online, N), system_info(schedulers_online) = N.
    assert_eq!(
        after_info, 1,
        "system_info(schedulers_online) must equal 1 after system_flag(schedulers_online, 1); \
         got {after_info}"
    );

    // Zero (N=0): must be a badarg EXIT tuple (via catch).
    // OTP: erts_set_schedulers_online returns EINVAL -> badarg for N < 1.
    match elems[2].view() {
        ReprView::Tuple(t) if t.len() == 2 => match t[0].view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "EXIT",
                "system_flag(schedulers_online, 0) must raise badarg; got EXIT-like: {:?}",
                elems[2]
            ),
            _ => panic!(
                "system_flag(schedulers_online, 0) must raise badarg (EXIT tuple); got {:?}",
                elems[2]
            ),
        },
        _ => panic!(
            "system_flag(schedulers_online, 0) must raise badarg (caught as {{EXIT, badarg}}); \
             got {:?}",
            elems[2]
        ),
    }

    // Two (N=2): must be a badarg EXIT tuple on DREAM (single-scheduler, 2 > 1).
    // OTP: EINVAL -> badarg when N > erts_no_schedulers (=1 for DREAM).
    match elems[3].view() {
        ReprView::Tuple(t) if t.len() == 2 => match t[0].view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "EXIT",
                "system_flag(schedulers_online, 2) must raise badarg on single-scheduler; \
                 got EXIT-like: {:?}",
                elems[3]
            ),
            _ => panic!(
                "system_flag(schedulers_online, 2) must raise badarg (EXIT tuple); got {:?}",
                elems[3]
            ),
        },
        _ => panic!(
            "system_flag(schedulers_online, 2) must raise badarg on DREAM \
             (single-scheduler: 2 > 1); got {:?}",
            elems[3]
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics(garbage_collection)` end-to-end shape contract:
/// `{NumGcs, WordsReclaimed, 0}` -- a 3-tuple whose third element is always 0
/// and whose first two are non-negative, monotone integers.
///
/// This tests the SHAPE through the full VM stack (not just the unit level).
/// The monotonicity check runs two calls: After >= Before for both counters.
/// Forcing `erlang:garbage_collect()` between the two calls guarantees at least
/// one GC fires node-wide, so `NumGcs_after > NumGcs_before` is expected.
///
/// OTP 29.0.5:
///   statistics(garbage_collection) -> {366,443738,0}
///   statistics(garbage_collection) after gc -> {367,443937,0}  (both counters grew)
///
/// OTP source: erts/emulator/beam/erl_bif_info.c::statistics_1 `am_garbage_collection`.
#[test]
fn statistics_garbage_collection_shape_and_monotonicity_via_full_vm() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("stats-gc-shape");

    // Snapshot before; allocate to create heap pressure; force GC; snapshot after.
    // Returns {Before, After} where each is statistics(garbage_collection).
    compile(
        &erlc,
        &dir,
        "stats_gc_shape",
        "-module(stats_gc_shape).\n\
         -export([run/0]).\n\
         run() ->\n\
             Before = erlang:statistics(garbage_collection),\n\
             _ = lists:seq(1, 2000),\n\
             erlang:garbage_collect(),\n\
             After = erlang:statistics(garbage_collection),\n\
             {Before, After}.\n",
    );

    let value = drive_caller(&dir, "stats_gc_shape");
    let ReprView::Tuple(outer) = value.view() else {
        panic!("expected {{Before, After}} 2-tuple, got {value:?}");
    };
    assert_eq!(outer.len(), 2);

    let assert_gc_triple = |snap: &Term, label: &str| -> (i64, i64) {
        match snap.view() {
            ReprView::Tuple(t) if t.len() == 3 => {
                let (n, w, z) = (t[0].view(), t[1].view(), t[2].view());
                let (ReprView::Int(num_gcs), ReprView::Int(words), ReprView::Int(zero)) = (n, w, z)
                else {
                    panic!(
                        "statistics(garbage_collection) {label} elements must be integers; \
                         got {:?}",
                        snap
                    );
                };
                assert!(
                    num_gcs >= 0,
                    "statistics(garbage_collection) {label} NumGcs must be >= 0; got {num_gcs}"
                );
                assert!(
                    words >= 0,
                    "statistics(garbage_collection) {label} WordsReclaimed must be >= 0; \
                     got {words}"
                );
                // OTP: third element is ALWAYS 0 (historically 'calls', now unused).
                // Authority: erl_bif_info.c::statistics_1 am_garbage_collection.
                assert_eq!(
                    zero, 0,
                    "statistics(garbage_collection) {label} third element must be 0 \
                     (OTP hard-codes it); got {zero}"
                );
                (num_gcs, words)
            }
            _ => panic!(
                "statistics(garbage_collection) {label} must be a 3-tuple \
                 {{NumGcs, WordsReclaimed, 0}}; got {snap:?}"
            ),
        }
    };

    let (gcs_before, words_before) = assert_gc_triple(&outer[0], "before");
    let (gcs_after, words_after) = assert_gc_triple(&outer[1], "after");

    // Monotone: counters never decrease.
    assert!(
        gcs_after >= gcs_before,
        "statistics(garbage_collection) NumGcs must be monotone: \
         after ({gcs_after}) >= before ({gcs_before})"
    );
    assert!(
        words_after >= words_before,
        "statistics(garbage_collection) WordsReclaimed must be monotone: \
         after ({words_after}) >= before ({words_before})"
    );
    // An explicit garbage_collect/0 must advance the GC count.
    assert!(
        gcs_after > gcs_before,
        "an explicit garbage_collect/0 must advance NumGcs: \
         after ({gcs_after}) > before ({gcs_before})"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn garbage_collection_statistics_are_isolated_across_vms_and_recreation() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("stats-gc-vm-isolation");
    compile(
        &erlc,
        &dir,
        "stats_gc_vm_isolation",
        "-module(stats_gc_vm_isolation).\n\
         -export([snapshot/0, collect/0]).\n\
         snapshot() -> erlang:statistics(garbage_collection).\n\
         collect() ->\n\
             _Garbage = build(2000, []),\n\
             erlang:garbage_collect(),\n\
             erlang:statistics(garbage_collection).\n\
         build(0, Acc) -> Acc;\n\
         build(N, Acc) -> build(N - 1, [N | Acc]).\n",
    );

    let mut a = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut b = Scheduler::new(AtomTable::default(), BifTable::new());
    let sibling = a.new_sibling(dreamvm_sched::SchedulerId(2));
    assert!(std::sync::Arc::ptr_eq(
        &a.vm_registries().gc_accounting,
        &sibling.vm_registries().gc_accounting
    ));
    drop(sibling);
    let module_a = install_module(&mut a, &dir, "stats_gc_vm_isolation");
    let module_b = install_module(&mut b, &dir, "stats_gc_vm_isolation");

    let b_before = gc_pair(&drive_function(&mut b, module_b.clone(), "snapshot"));
    let a_after = gc_pair(&drive_function(&mut a, module_a.clone(), "collect"));
    assert!(
        a_after.0 > 0,
        "VM A must complete at least one real collection"
    );
    assert_eq!(
        gc_pair(&drive_function(&mut b, module_b.clone(), "snapshot")),
        b_before,
        "VM A collections must not advance VM B"
    );

    let a_before_b = gc_pair(&drive_function(&mut a, module_a.clone(), "snapshot"));
    let b_after = gc_pair(&drive_function(&mut b, module_b, "collect"));
    assert!(b_after.0 > b_before.0);
    assert_eq!(
        gc_pair(&drive_function(&mut a, module_a, "snapshot")),
        a_before_b,
        "VM B collections must not advance VM A"
    );

    drop(a);
    let mut recreated = Scheduler::new(AtomTable::default(), BifTable::new());
    let recreated_module = install_module(&mut recreated, &dir, "stats_gc_vm_isolation");
    assert_eq!(
        gc_pair(&drive_function(
            &mut recreated,
            recreated_module,
            "snapshot"
        )),
        (0, 0),
        "a recreated VM must start with fresh GC totals"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:statistics(io)` end-to-end nested-tuple shape contract:
/// `{{input, In}, {output, Out}}` -- an outer 2-tuple holding two inner 2-tuples,
/// each tagged with the atom `input` or `output` and a non-negative integer.
///
/// OTP 29.0.5 probe:
///   statistics(io) -> {{input,50},{output,11}}
///   statistics(io) 2nd call -> {{input,50},{output,11}}  (same -- monotone non-decreasing)
///
/// OTP source: erts/emulator/beam/erl_bif_info.c::statistics_1 `am_io`.
#[test]
fn statistics_io_nested_shape_and_monotonicity_via_full_vm() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("stats-io-shape");

    // Two successive calls to statistics(io); second must be >= first.
    compile(
        &erlc,
        &dir,
        "stats_io_shape",
        "-module(stats_io_shape).\n\
         -export([run/0]).\n\
         run() ->\n\
             First = erlang:statistics(io),\n\
             Second = erlang:statistics(io),\n\
             {First, Second}.\n",
    );

    let value = drive_caller(&dir, "stats_io_shape");
    let ReprView::Tuple(outer) = value.view() else {
        panic!("expected {{First, Second}} 2-tuple, got {value:?}");
    };
    assert_eq!(outer.len(), 2);

    let assert_io_shape = |snap: &Term, label: &str| -> (i64, i64) {
        match snap.view() {
            ReprView::Tuple(t) if t.len() == 2 => {
                // {input, In}
                let (in_bytes, out_bytes);
                match t[0].view() {
                    ReprView::Tuple(inp) if inp.len() == 2 => {
                        match inp[0].view() {
                            ReprView::Atom(a) => assert_eq!(
                                a.atom().as_str(),
                                "input",
                                "statistics(io) {label} first nested tuple must be tagged \
                                 `input`; got {:?}",
                                inp[0]
                            ),
                            _ => panic!(
                                "statistics(io) {label} inner[0] tag must be `input` atom; \
                                 got {:?}",
                                inp[0]
                            ),
                        }
                        in_bytes = match inp[1].view() {
                            ReprView::Int(n) => {
                                assert!(n >= 0, "io {label} input bytes must be >= 0; got {n}");
                                n
                            }
                            _ => panic!(
                                "statistics(io) {label} {{input, N}} N must be integer; got {:?}",
                                inp[1]
                            ),
                        };
                    }
                    _ => panic!(
                        "statistics(io) {label} first element must be {{input, N}}; got {:?}",
                        t[0]
                    ),
                }
                // {output, Out}
                match t[1].view() {
                    ReprView::Tuple(out) if out.len() == 2 => {
                        match out[0].view() {
                            ReprView::Atom(a) => assert_eq!(
                                a.atom().as_str(),
                                "output",
                                "statistics(io) {label} second nested tuple must be tagged \
                                 `output`; got {:?}",
                                out[0]
                            ),
                            _ => panic!(
                                "statistics(io) {label} inner[1] tag must be `output` atom; \
                                 got {:?}",
                                out[0]
                            ),
                        }
                        out_bytes = match out[1].view() {
                            ReprView::Int(n) => {
                                assert!(n >= 0, "io {label} output bytes must be >= 0; got {n}");
                                n
                            }
                            _ => panic!(
                                "statistics(io) {label} {{output, N}} N must be integer; \
                                 got {:?}",
                                out[1]
                            ),
                        };
                    }
                    _ => panic!(
                        "statistics(io) {label} second element must be {{output, N}}; got {:?}",
                        t[1]
                    ),
                }
                (in_bytes, out_bytes)
            }
            _ => panic!(
                "statistics(io) {label} must be {{{{input, In}}, {{output, Out}}}}; got {snap:?}"
            ),
        }
    };

    let (in1, out1) = assert_io_shape(&outer[0], "first");
    let (in2, out2) = assert_io_shape(&outer[1], "second");

    // Counters are monotone non-decreasing (OTP never decrements them).
    assert!(
        in2 >= in1,
        "statistics(io) input bytes must be monotone non-decreasing: \
         second ({in2}) >= first ({in1})"
    );
    assert!(
        out2 >= out1,
        "statistics(io) output bytes must be monotone non-decreasing: \
         second ({out2}) >= first ({out1})"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_flag(error_logger, silent)` accepts atoms and returns the
/// previously-stored value.
///
/// OTP source: `bif.c::system_flag_2` `am_error_logger` arm.
#[test]
fn system_flag_error_logger_round_trips() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-el");

    compile(
        &erlc,
        &dir,
        "sys_flag_error_logger",
        "-module(sys_flag_error_logger).\n\
         -export([run/0]).\n\
         run() ->\n\
             Old = erlang:system_flag(error_logger, silent),\n\
             New = erlang:system_flag(error_logger, tty),\n\
             erlang:system_flag(error_logger, Old),\n\
             {Old, New}.\n",
    );

    let value = drive_caller(&dir, "sys_flag_error_logger");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);
    let ReprView::Atom(old_a) = elems[0].view() else {
        panic!("old error_logger must be atom, got {:?}", elems[0]);
    };
    assert_eq!(
        old_a.atom().as_str(),
        "false",
        "initial error_logger must be 'false'"
    );
    let ReprView::Atom(new_a) = elems[1].view() else {
        panic!("new error_logger must be atom, got {:?}", elems[1]);
    };
    assert_eq!(
        new_a.atom().as_str(),
        "silent",
        "after set to silent, must return 'silent'"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// #si-creation: erlang:system_info(creation) (task #95)
// ---------------------------------------------------------------------------

/// `erlang:system_info(creation)` on a non-distributed node returns `0`.
///
/// OTP behaviour: `erts_this_node->creation` is initialised to `0` via
/// `erts_set_this_node(am_Noname, 0)` for non-distributed nodes
/// (`dist.c::init_this_node`).  DREAM mirrors this by not calling
/// `seed_node_creation` until after `DreamNode::listen()` succeeds.
///
/// OTP source: `erl_bif_info.c::system_info_1` `am_creation`.
#[test]
fn system_info_creation_non_distributed_is_zero() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("si-creation-zero");

    compile(
        &erlc,
        &dir,
        "si_creation_zero",
        "-module(si_creation_zero).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:system_info(creation).\n",
    );

    let value = drive_caller(&dir, "si_creation_zero");
    match value.view() {
        ReprView::Int(n) => assert_eq!(
            n, 0,
            "system_info(creation) on a non-distributed node must be 0"
        ),
        other => panic!("system_info(creation) must return an integer, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info(creation)` after `seed_node_creation` returns the seeded value.
///
/// In production the daemon calls `seed_node_creation` immediately after
/// `DreamNode::listen()` returns the EPMD-assigned creation (a value >= 1).
/// This test seeds a fixed creation (42) to confirm the BIF reads the per-VM
/// registry and returns the correct value.
///
/// OTP source: `erl_bif_info.c::system_info_1` `am_creation`.
#[test]
fn system_info_creation_distributed_returns_seeded_value() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("si-creation-dist");

    compile(
        &erlc,
        &dir,
        "si_creation_dist",
        "-module(si_creation_dist).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:system_info(creation).\n",
    );

    // Build a scheduler, seed creation=42 (simulating a post-EPMD daemon),
    // then run the BEAM code to confirm the BIF reads the seeded value.
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let vm_regs = sched.vm_registries();
    dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, 42);

    let bytes = std::fs::read(dir.join("si_creation_dist.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let value = {
        let mut result = None;
        let mut idle_parks = 0;
        for _ in 0..2_000 {
            match sched.run_one() {
                RunResult::Exited(pid, _, v) if pid == entry => {
                    result = Some(v);
                    break;
                }
                RunResult::Exception(pid, err) if pid == entry => {
                    panic!("entry raised: {err:?}")
                }
                RunResult::Drained => {
                    sched.park_for_io_public(10);
                    idle_parks += 1;
                    assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
                }
                _ => idle_parks = 0,
            }
        }
        result.expect("entry did not reach a terminal state in 2000 slots")
    };

    match value.view() {
        ReprView::Int(n) => assert_eq!(
            n, 42,
            "system_info(creation) after seed_node_creation(42) must return 42"
        ),
        other => panic!("system_info(creation) must return an integer, got {other:?}"),
    }

    // Restore creation to 0 so other tests in this process are unaffected.
    dreamvm_bif_erlang::lifecycle::seed_node_creation(&vm_regs, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_flag(fullsweep_after, -1)` raises `badarg`.
///
/// OTP source: `bif.c::system_flag_2` validates non-negative integer.
#[test]
fn system_flag_negative_value_raises_badarg() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sys-flag-badarg");

    compile(
        &erlc,
        &dir,
        "sys_flag_badarg",
        "-module(sys_flag_badarg).\n\
         -export([run/0]).\n\
         run() ->\n\
             try erlang:system_flag(fullsweep_after, -1) of\n\
                 _ -> bad\n\
             catch\n\
                 error:badarg -> ok\n\
             end.\n",
    );

    let value = drive_caller(&dir, "sys_flag_badarg");
    let ReprView::Atom(a) = value.view() else {
        panic!("expected atom ok, got {value:?}");
    };
    assert_eq!(
        a.atom().as_str(),
        "ok",
        "system_flag(fullsweep_after, -1) must raise badarg"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Task #120: erts_internal:scheduler_wall_time/1 + erlang:statistics/1
// ---------------------------------------------------------------------------

/// `erts_internal:scheduler_wall_time(true)` returns a list with one
/// `{SchedId, ActiveUs, TotalUs}` tuple after some work has been done.
/// The values must be non-negative integers and `TotalUs >= ActiveUs`.
#[test]
fn scheduler_wall_time_enable_returns_accumulator_list() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("swt-enable");

    compile(
        &erlc,
        &dir,
        "swt_enable",
        "-module(swt_enable).\n\
         -export([run/0]).\n\
         run() ->\n\
             % Enable measurement; return value is prev state (false).\n\
             Prev = erts_internal:scheduler_wall_time(true),\n\
             % Do some arithmetic work so the slot count advances.\n\
             % (Pure inline arithmetic: no cross-module calls required.)\n\
             _ = 1 + 2 + 3 + 4 + 5,\n\
             _ = erlang:abs(-42),\n\
             % statistics/1 should now return a list.\n\
             SWT = erlang:statistics(scheduler_wall_time),\n\
             % Disable again (cleanup).\n\
             _DisablePrev = erts_internal:scheduler_wall_time(false),\n\
             {Prev, SWT}.\n",
    );

    let value = drive_caller(&dir, "swt_enable");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected {{Prev, SWT}} 2-tuple");

    // Prev must be `false` (measurement was disabled before this call).
    match elems[0].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "false",
            "prev state before enable must be false"
        ),
        other => panic!("prev state must be atom false, got {other:?}"),
    }

    // SWT must be a non-empty list of {SchedId, ActiveUs, TotalUs} tuples.
    let mut cur = &elems[1];
    let mut count = 0usize;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let (head, tail) = (pair_h, pair_t);
                match head.view() {
                    ReprView::Tuple(t) if t.len() == 3 => {
                        let id = match t[0].view() {
                            ReprView::Int(n) => n,
                            other => panic!("SchedId must be int, got {other:?}"),
                        };
                        let active = match t[1].view() {
                            ReprView::Int(n) => n,
                            other => panic!("ActiveUs must be int, got {other:?}"),
                        };
                        let total = match t[2].view() {
                            ReprView::Int(n) => n,
                            other => panic!("TotalUs must be int, got {other:?}"),
                        };
                        assert_eq!(id, 1, "single scheduler must have id 1");
                        assert!(active >= 0, "active_us must be >= 0");
                        assert!(total >= 0, "total_us must be >= 0");
                        assert!(
                            total >= active,
                            "total_us ({total}) must be >= active_us ({active})"
                        );
                    }
                    other => panic!("list element must be 3-tuple, got {other:?}"),
                }
                cur = tail;
                count += 1;
            }
            other => panic!("swt list must be proper list, got {other:?}"),
        }
    }
    assert_eq!(
        count, 1,
        "single scheduler: list must have exactly one entry"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// At `+S3`, `erlang:statistics(scheduler_wall_time)` returns one entry per
/// normal scheduler (ids 1, 2, 3), with `Active=0` for the idle ones --
/// matching OTP's one-record-per-scheduler gather
/// (`erl_process.c::erts_get_sched_wall_time`). This harness drives a single
/// scheduler thread, so only scheduler 1 records busy time; 2 and 3 are idle
/// and must still appear with `Active=0`.
#[test]
fn scheduler_wall_time_reports_all_schedulers_at_plus_s3() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("swt-plus-s3");

    compile(
        &erlc,
        &dir,
        "swt_s3",
        "-module(swt_s3).\n\
         -export([run/0]).\n\
         run() ->\n\
             _ = erts_internal:scheduler_wall_time(true),\n\
             _ = 1 + 2 + 3 + 4 + 5,\n\
             _ = erlang:abs(-42),\n\
             SWT = erlang:statistics(scheduler_wall_time),\n\
             _ = erts_internal:scheduler_wall_time(false),\n\
             SWT.\n",
    );

    let value = drive_caller_with_scheduler_count(&dir, "swt_s3", 3);

    // Collect the {Id, Active, Total} triples, sorted-by-id as DREAM emits.
    let mut ids = Vec::new();
    let mut cur = value.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Tuple(t) if t.len() == 3 => {
                        let int = |x: &Term| match x.view() {
                            ReprView::Int(n) => n,
                            other => panic!("triple field must be int, got {other:?}"),
                        };
                        let (id, active, total) = (int(&t[0]), int(&t[1]), int(&t[2]));
                        assert!(active >= 0 && total >= 0, "non-negative us");
                        assert!(total >= active, "Active <= Total for id {id}");
                        ids.push(id);
                    }
                    other => panic!("list element must be 3-tuple, got {other:?}"),
                }
                cur = tail.clone();
            }
            other => panic!("swt list must be a proper list, got {other:?}"),
        }
    }
    assert_eq!(
        ids,
        vec![1, 2, 3],
        "+S3 must report one entry per normal scheduler (ids 1,2,3)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// OTP gathers statistics from every normal scheduler, including schedulers
/// parked by `+S N:M`. With four total and two online schedulers, both
/// scheduler wall-time and DREAM's normal-scheduler msacc subset therefore
/// contain four records rather than two.
#[test]
fn scheduler_statistics_include_offline_schedulers_at_plus_s4_2() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-plus-s4-2");

    compile(
        &erlc,
        &dir,
        "statistics_s4_2",
        "-module(statistics_s4_2).\n\
         -export([run/0]).\n\
         run() ->\n\
             _ = erts_internal:scheduler_wall_time(true),\n\
             SWT = erlang:statistics(scheduler_wall_time),\n\
             MSA = erlang:statistics(microstate_accounting),\n\
             Result = {erlang:system_info(schedulers),\n\
                       erlang:system_info(schedulers_online),\n\
                       erlang:length(SWT), erlang:length(MSA)},\n\
             _ = erts_internal:scheduler_wall_time(false),\n\
             Result.\n",
    );

    let value = drive_caller_with_scheduler_counts(&dir, "statistics_s4_2", 4, 2);
    let ReprView::Tuple(fields) = value.view() else {
        panic!("statistics fixture must return a tuple, got {value:?}");
    };
    let values: Vec<i64> = fields
        .iter()
        .map(|field| match field.view() {
            ReprView::Int(value) => value,
            other => panic!("statistics fixture field must be an integer, got {other:?}"),
        })
        .collect();
    assert_eq!(values, vec![4, 2, 4, 4]);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Scheduler snapshot work is charged through the shared runtime-intercept
/// seam, including invocation through an external fun. Increasing the fixed
/// scheduler set from one to four adds exactly the three additional records
/// the gather constructs.
#[test]
fn scheduler_statistics_charge_each_snapshot_record_through_external_fun() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("statistics-reductions");

    compile(
        &erlc,
        &dir,
        "statistics_reductions",
        "-module(statistics_reductions).\n\
         -export([run/0]).\n\
         run() ->\n\
             Gather = fun erlang:statistics/1,\n\
             {Before, _} = erlang:statistics(exact_reductions),\n\
             _ = Gather(microstate_accounting),\n\
             {After, _} = erlang:statistics(exact_reductions),\n\
             After - Before.\n",
    );

    let one = drive_caller_with_scheduler_count(&dir, "statistics_reductions", 1);
    let four = drive_caller_with_scheduler_count(&dir, "statistics_reductions", 4);
    let int = |term: Term| match term.view() {
        ReprView::Int(value) => value,
        other => panic!("reduction fixture must return an integer, got {other:?}"),
    };
    assert_eq!(
        int(four) - int(one),
        3,
        "four schedulers construct and charge three more records than one"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:scheduler_wall_time(false)` disables measurement;
/// subsequent `erlang:statistics(scheduler_wall_time)` returns `undefined`.
#[test]
fn scheduler_wall_time_disable_returns_undefined_from_statistics() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("swt-disable");

    compile(
        &erlc,
        &dir,
        "swt_disable",
        "-module(swt_disable).\n\
         -export([run/0]).\n\
         run() ->\n\
             % Enable first.\n\
             _ = erts_internal:scheduler_wall_time(true),\n\
             % Disable; returns the previous state (true).\n\
             Prev = erts_internal:scheduler_wall_time(false),\n\
             % statistics/1 must return undefined when disabled.\n\
             SWT = erlang:statistics(scheduler_wall_time),\n\
             {Prev, SWT}.\n",
    );

    let value = drive_caller(&dir, "swt_disable");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2);

    // Prev must be `true` (was enabled before the disable call).
    match elems[0].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "true",
            "prev state before disable must be true"
        ),
        other => panic!("prev state must be atom true, got {other:?}"),
    }

    // SWT must be the atom `undefined`.
    match elems[1].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "undefined",
            "statistics(scheduler_wall_time) must be undefined when disabled"
        ),
        other => panic!("expected undefined atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Re-enable after disable resets accumulators: the list returned after
/// the second enable starts with fresh (typically small) values, not the
/// accumulated totals from the first enable window.
#[test]
fn scheduler_wall_time_re_enable_resets_accumulators() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("swt-reset");

    compile(
        &erlc,
        &dir,
        "swt_reset",
        "-module(swt_reset).\n\
         -export([run/0]).\n\
         run() ->\n\
             % Enable, do some arithmetic work, disable.\n\
             _ = erts_internal:scheduler_wall_time(true),\n\
             _ = erlang:abs(-99),\n\
             _ = erts_internal:scheduler_wall_time(false),\n\
             % Re-enable.  Accumulators reset to 0.\n\
             _ = erts_internal:scheduler_wall_time(true),\n\
             SWT = erlang:statistics(scheduler_wall_time),\n\
             _ = erts_internal:scheduler_wall_time(false),\n\
             SWT.\n",
    );

    let value = drive_caller(&dir, "swt_reset");

    // Must be a list with one entry.
    match value.view() {
        ReprView::Cons(pair_h, pair_t) => {
            let (head, tail) = (pair_h, pair_t);
            // Tail must be nil (single-element list).
            assert!(
                matches!(tail.view(), ReprView::Nil),
                "single-scheduler list must have one element"
            );
            match head.view() {
                ReprView::Tuple(t) if t.len() == 3 => {
                    // After reset, both counters start from 0.  We cannot
                    // assert total == 0 (slots may fire between enable and
                    // the statistics call), but we can assert both are >= 0
                    // and that the entry is well-formed.
                    let active = match t[1].view() {
                        ReprView::Int(n) => n,
                        other => panic!("ActiveUs must be int, got {other:?}"),
                    };
                    let total = match t[2].view() {
                        ReprView::Int(n) => n,
                        other => panic!("TotalUs must be int, got {other:?}"),
                    };
                    assert!(active >= 0, "active_us after reset must be >= 0");
                    assert!(total >= 0, "total_us after reset must be >= 0");
                    assert!(
                        total >= active,
                        "total ({total}) must be >= active ({active}) after reset"
                    );
                }
                other => panic!("expected 3-tuple in list, got {other:?}"),
            }
        }
        other => panic!("expected non-empty list from swt_reset, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info({wordsize, internal|external})` -- tuple-form key (B3).
///
/// OTP source: `erl_bif_info.c::system_info_1` handles `{wordsize, internal}`
/// and `{wordsize, external}` as two-element tuple keys.  On 64-bit hosts both
/// return 8.  DREAM's dispatch previously only handled atom-form keys, causing
/// `badarg` for tuple keys.
#[test]
fn erlang_system_info_wordsize_tuple_form_returns_integer() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("sysinfo-wordsize-tuple");

    compile(
        &erlc,
        &dir,
        "erlang_sysinfo_wordsize",
        "-module(erlang_sysinfo_wordsize).\n\
         -export([run/0]).\n\
         run() ->\n\
             WI = erlang:system_info({wordsize, internal}),\n\
             WE = erlang:system_info({wordsize, external}),\n\
             {WI, WE}.\n",
    );

    let value = drive_caller(&dir, "erlang_sysinfo_wordsize");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected {{WI, WE}}");

    // Both should be positive integers (4 or 8 on 32/64-bit).
    for (label, elem) in [
        ("wordsize_internal", &elems[0]),
        ("wordsize_external", &elems[1]),
    ] {
        match elem.view() {
            ReprView::Int(n) => {
                assert!(n == 4 || n == 8, "{label} must be 4 or 8, got {n}");
            }
            other => panic!("{label} must be an integer, got {other:?}"),
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info/1` B4 observer_cli keys: `port_parallelism`,
/// `multi_scheduling`, `kernel_poll`, `threads`, `system_architecture`,
/// `alloc_util_allocators`.
///
/// These were all previously `badarg`.  OTP sources:
///   `erl_bif_info.c::system_info_1` `am_port_parallelism`,
///   `am_multi_scheduling`, `am_kernel_poll`, `am_threads`,
///   `am_system_architecture`, `am_alloc_util_allocators`.
#[test]
fn erlang_system_info_observer_cli_keys_return_correct_shapes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP not installed");
        return;
    };
    let dir = unique_tmpdir("sysinfo-observer-cli");

    compile(
        &erlc,
        &dir,
        "erlang_sysinfo_observer_cli",
        "-module(erlang_sysinfo_observer_cli).\n\
         -export([run/0]).\n\
         run() ->\n\
             PP  = erlang:system_info(port_parallelism),\n\
             MS  = erlang:system_info(multi_scheduling),\n\
             KP  = erlang:system_info(kernel_poll),\n\
             TH  = erlang:system_info(threads),\n\
             SA  = erlang:system_info(system_architecture),\n\
             AUA = erlang:system_info(alloc_util_allocators),\n\
             {PP, MS, KP, TH, SA, AUA}.\n",
    );

    let value = drive_caller(&dir, "erlang_sysinfo_observer_cli");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 6-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 6, "expected 6-tuple, got {value:?}");

    // port_parallelism: `false` atom.
    match elems[0].view() {
        ReprView::Atom(a) => {
            assert_eq!(a.atom().as_str(), "false", "port_parallelism must be false")
        }
        other => panic!("port_parallelism must be atom, got {other:?}"),
    }

    // multi_scheduling: `enabled` atom -- OTP returns `enabled` whenever
    // there are no active blockers (always, on a normal boot), regardless
    // of scheduler count. (Was wrongly `disabled`; fixed to match OTP 29.)
    match elems[1].view() {
        ReprView::Atom(a) => {
            assert_eq!(
                a.atom().as_str(),
                "enabled",
                "multi_scheduling must be enabled"
            )
        }
        other => panic!("multi_scheduling must be atom, got {other:?}"),
    }

    // kernel_poll: `true` atom. OTP 29 removed the legacy `+K` opt-in -- kernel
    // poll (epoll) is always on; DREAM's tokio reactor is epoll-backed on Linux,
    // so `true` is both OTP-correct and honest (see dreamvm-interp's
    // runtime_system_info kernel_poll parity fix).
    match elems[2].view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "true", "kernel_poll must be true"),
        other => panic!("kernel_poll must be atom, got {other:?}"),
    }

    // threads: `true` atom (cargo always compiles with Rust std threading).
    match elems[3].view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "true", "threads must be true"),
        other => panic!("threads must be atom, got {other:?}"),
    }

    // system_architecture: a non-empty charlist.
    match elems[4].view() {
        ReprView::Cons(_, _) => {}
        ReprView::Nil => panic!("system_architecture must be a non-empty charlist"),
        other => panic!("system_architecture must be a charlist, got {other:?}"),
    }

    // alloc_util_allocators: a non-empty list of allocator-name atoms.
    // DREAM has no ERTS alloc_util allocators but reports the OTP-shaped
    // name list (10 atoms) for tool compatibility (observer_cli reads it),
    // the same "emulated" pattern as system_info(version). (Was wrongly [].)
    match elems[5].view() {
        ReprView::Cons(_, _) => {}
        other => panic!("alloc_util_allocators must be a non-empty list, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Process-dictionary BIFs through the dynamic-apply dispatch sites
// ---------------------------------------------------------------------------
//
// The seven pdict MFAs (`erlang:get/{0,1}`, `put/2`, `erase/{0,1}`,
// `get_keys/{0,1}`) live on the live interpreted process, served against
// `Process::pdict_*` by `dispatch_pdict_intercept` on the CallExt path. The
// pdict BIFs are also *registered* in the static BifTable -- as misroute
// stubs that raise `error:dream_pdict_misroute` -- for `is_builtin/3` BEAM
// compat and IR-lowering bookkeeping. The dynamic-apply sites (`Apply` /
// `ApplyLast` opcodes, the external-fun `call_fun` branch, the
// `erlang:apply/2,3` intercepts) consulted the registries first, so a pdict
// call routed via apply resolved to the stub and RAISED where OTP serves the
// dictionary. erl_eval routes every shell call through apply, so the gap made
// `put(foo, bar).` in the `dreamvm erl` REPL raise -- a BEAM divergence.
//
// `dispatch_pdict_bif_for_apply` (the `&mut self.process` sibling of
// `dispatch_runtime_bif_for_apply`) closes the gap at all five sites. Each
// fixture passes the target module atom as a RUNTIME ARGUMENT so OTP 29 erlc
// cannot constant-fold the dynamic call into a `call_ext` (verified via
// `erlc -S`: the shapes emit `{apply,N}`, `{apply_last,N,D}`, `call_fun2`,
// and `call_ext apply/{2,3}` respectively).
//
// OTP return shapes probed empirically against OTP 29.0.5:
//   put(K,V) new -> undefined; put(K,V) existing -> old value
//   get(K) hit -> value; get(K) miss -> undefined
//   erase(K) hit -> value; erase(K) miss -> undefined

/// An atom term from a UTF-8 name.
fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("atom"))
}

/// A single-element list `[T]`.
fn list1(t: Term) -> Term {
    Term::cons(t, Term::nil())
}

/// `Apply` opcode (non-tail): `M:put(...)` and `M:get(...)` both emit
/// `{apply, N}`. The get result feeds an arithmetic op, pinning the read in
/// non-tail position. Round-trips a put + get back through the live pdict.
#[test]
fn pdict_round_trip_via_apply_opcode() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("pdict-apply-op");
    compile(
        &erlc,
        &dir,
        "pd_apply_op",
        "-module(pd_apply_op).\n\
         -export([run/1]).\n\
         run(M) ->\n\
             M:put(counter, 41),\n\
             V = M:get(counter),\n\
             V + 1.\n",
    );
    let value = drive_caller_with_args(&dir, "pd_apply_op", vec![erlang_atom()]);
    match value.view() {
        ReprView::Int(n) => assert_eq!(n, 42, "Apply opcode: get(counter) + 1 must be 42"),
        other => panic!("Apply opcode: expected 42, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `ApplyLast` opcode (tail): a `phash2` call before the tail `M:get/1`
/// forces a live Y-frame, so the read emits `{apply_last, 1, 1}` (dealloc 1).
#[test]
fn pdict_round_trip_via_apply_last_opcode() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("pdict-applylast");
    compile(
        &erlc,
        &dir,
        "pd_applylast",
        "-module(pd_applylast).\n\
         -export([run/1]).\n\
         run(M) ->\n\
             M:put(slot, ready),\n\
             _ = erlang:phash2(M),\n\
             M:get(slot).\n",
    );
    let value = drive_caller_with_args(&dir, "pd_applylast", vec![erlang_atom()]);
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "ready",
            "ApplyLast opcode: get(slot) must return 'ready'"
        ),
        other => panic!("ApplyLast opcode: expected 'ready', got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `call_fun` external-fun branch: `fun M:put/2` / `fun M:get/1` with runtime
/// M go through `erlang:make_fun/3` + `call_fun2`; the closure dispatch
/// resolves the external pdict MFA at call time.
#[test]
fn pdict_round_trip_via_external_fun_call() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("pdict-extfun");
    compile(
        &erlc,
        &dir,
        "pd_extfun",
        "-module(pd_extfun).\n\
         -export([run/1]).\n\
         run(M) ->\n\
             Fput = fun M:put/2,\n\
             Fget = fun M:get/1,\n\
             Fput(key1, hello),\n\
             case Fget(key1) of V -> V end.\n",
    );
    let value = drive_caller_with_args(&dir, "pd_extfun", vec![erlang_atom()]);
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "hello",
            "call_fun (external): get(key1) must return 'hello'"
        ),
        other => panic!("call_fun (external): expected 'hello', got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/2` intercept: an external `fun M:get/1` applied with a
/// RUNTIME args list stays `{call_ext, 2, apply/2}` (a literal list folds to
/// `call_fun2`). This is erl_eval's path for `apply(fun erlang:get/1, [K]).`
#[test]
fn pdict_round_trip_via_apply2_intercept() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("pdict-apply2");
    compile(
        &erlc,
        &dir,
        "pd_apply2",
        "-module(pd_apply2).\n\
         -export([run/2]).\n\
         run(M, GetArgs) ->\n\
             Fput = fun M:put/2,\n\
             Fput(box, 7),\n\
             Fget = fun M:get/1,\n\
             V = erlang:apply(Fget, GetArgs),\n\
             {ok, V}.\n",
    );
    let value = drive_caller_with_args(&dir, "pd_apply2", vec![erlang_atom(), list1(atom("box"))]);
    match value.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match (elems[0].view(), elems[1].view()) {
            (ReprView::Atom(k), ReprView::Int(n)) => {
                assert_eq!(k.atom().as_str(), "ok");
                assert_eq!(n, 7, "apply/2: get(box) must return 7");
            }
            _ => panic!("apply/2: expected {{ok, 7}}, got {value:?}"),
        },
        other => panic!("apply/2: expected 2-tuple, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply/3` intercept: `erlang:apply(M, put, PutArgs)` with a RUNTIME
/// args list stays `{call_ext, 3, apply/3}` (a literal list folds to the
/// `apply` opcode). Round-trips put through apply/3, reads back via the
/// `apply` opcode.
#[test]
fn pdict_round_trip_via_apply3_intercept() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("pdict-apply3");
    compile(
        &erlc,
        &dir,
        "pd_apply3",
        "-module(pd_apply3).\n\
         -export([run/2]).\n\
         run(M, PutArgs) ->\n\
             erlang:apply(M, put, PutArgs),\n\
             V = erlang:apply(M, get, [pin]),\n\
             {got, V}.\n",
    );
    // PutArgs = [pin, done] -- runtime so apply/3 does not fold.
    let put_args = Term::cons(atom("pin"), Term::cons(atom("done"), Term::nil()));
    let value = drive_caller_with_args(&dir, "pd_apply3", vec![erlang_atom(), put_args]);
    match value.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match (elems[0].view(), elems[1].view()) {
            (ReprView::Atom(k), ReprView::Atom(v)) => {
                assert_eq!(k.atom().as_str(), "got");
                assert_eq!(
                    v.atom().as_str(),
                    "done",
                    "apply/3: get(pin) must return 'done'"
                );
            }
            _ => panic!("apply/3: expected {{got, done}}, got {value:?}"),
        },
        other => panic!("apply/3: expected 2-tuple, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pdict semantics through apply: `put` returns the prior value (or
/// `undefined`), `erase` returns the value (or `undefined`), `get_keys/0`
/// lists all keys, `get/0` lists all `{K,V}` pairs. Probed against OTP
/// 29.0.5. All calls route through the `apply` opcode (runtime M).
#[test]
fn pdict_return_shapes_match_otp_via_apply() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("pdict-shapes");
    compile(
        &erlc,
        &dir,
        "pd_shapes",
        "-module(pd_shapes).\n\
         -export([run/1]).\n\
         run(M) ->\n\
             P0 = M:put(k, v1),\n\
             P1 = M:put(k, v2),\n\
             E1 = M:erase(k),\n\
             Emiss = M:erase(k),\n\
             {P0, P1, E1, Emiss}.\n",
    );
    let value = drive_caller_with_args(&dir, "pd_shapes", vec![erlang_atom()]);
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4);
    // P0: put of a new key returns 'undefined'.
    match elems[0].view() {
        ReprView::Atom(a) => {
            assert_eq!(a.atom().as_str(), "undefined", "put(new) must be undefined")
        }
        other => panic!("put(new) must be undefined, got {other:?}"),
    }
    // P1: put of an existing key returns the prior value 'v1'.
    match elems[1].view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "v1", "put(existing) must return prior"),
        other => panic!("put(existing) must return 'v1', got {other:?}"),
    }
    // E1: erase of a present key returns its value 'v2'.
    match elems[2].view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "v2", "erase(hit) must return value"),
        other => panic!("erase(hit) must return 'v2', got {other:?}"),
    }
    // Emiss: erase of an absent key returns 'undefined'.
    match elems[3].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "undefined",
            "erase(miss) must be undefined"
        ),
        other => panic!("erase(miss) must be undefined, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Interp-level intercepts via a native higher-order BIF callback carrier.
///
/// When an external `fun M:F/A` is handed DIRECTLY to a registered HO BIF
/// (`lists:filtermap/2` -- one of the HO BIFs DREAM serves natively rather than
/// via OTP's `lists.beam`), the native BIF stages the exact fun and ordered
/// arguments. The next scheduler slot invokes them through the ordinary
/// CallFunLast MFA funnel. That path must apply the same precedence the direct
/// `CallExt` / `apply/3` paths do: pdict and runtime-state intercepts, then the
/// ProcessBifTable, before the native BifTable and module-dispatch arms.
///
/// Two external funs, neither of which lives in the native `BifTable`:
///   * `fun erlang:get/1` -- a process-dictionary MFA (registered in the
///     BifTable only as a `dream_pdict_misroute` stub). Before the fix it hit
///     the native-BIF arm and raised. Now it reaches the live process dict.
///   * `fun erlang:is_process_alive/1` -- a process-aware BIF living in the
///     aggregated ProcessBifTable (it needs `&mut ProcessTable`). Before the
///     fix the apply path never threaded the `ProcessBifCtx`, so it fell to
///     module dispatch -> doomed autoload -> `undef`. Now it dispatches with
///     the ctx threaded, identical to a direct call.
///
/// OTP 29.0.5 oracle:
///   `put(a,true), put(b,false), lists:filtermap(fun erlang:get/1, [a,b])`
///     -> `[a]`  (a kept, b filtered)
///   `lists:filtermap(fun erlang:is_process_alive/1, [self()])`
///     -> `[Self]` (length 1: self is alive)
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn interp_intercepts_via_higher_order_bif_apply_fun() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("apply-fun-intercepts");
    compile(
        &erlc,
        &dir,
        "af_intercepts",
        "-module(af_intercepts).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:put(a, true),\n\
             erlang:put(b, false),\n\
             Pd = lists:filtermap(fun erlang:get/1, [a, b]),\n\
             Alive = lists:filtermap(fun erlang:is_process_alive/1, [self()]),\n\
             {Pd, length(Alive)}.\n",
    );
    let value = drive_caller(&dir, "af_intercepts");
    // {[a], 1}
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected a 2-tuple result, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "result must be a 2-tuple, got {value:?}");

    // Element 0: the pdict filtermap -> [a] (key b filtered because get(b) was
    // false). Proves the pdict intercept fired through apply_fun_inner instead
    // of raising dream_pdict_misroute.
    let ReprView::Cons(pd_head, pd_tail) = elems[0].view() else {
        panic!(
            "pdict filtermap result must be the non-empty list [a], got {:?}",
            elems[0]
        );
    };
    match pd_head.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "a", "kept key must be 'a'"),
        other => panic!("kept element must be atom 'a', got {other:?}"),
    }
    assert!(
        matches!(pd_tail.view(), ReprView::Nil),
        "only key 'a' must survive the pdict filtermap (b was false), got tail {:?}",
        pd_tail
    );

    // Element 1: is_process_alive filtermap kept self() -> length 1. Proves the
    // process-aware BIF dispatched (ProcessBifCtx threaded) through
    // apply_fun_inner; before the fix this raised undef.
    match elems[1].view() {
        ReprView::Int(1) => {}
        other => panic!(
            "is_process_alive(self()) via apply_fun must return true (length 1), got {other:?}"
        ),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Non-runtime intercept families via a native higher-order BIF
/// staged callback carrier.
///
/// The sibling test `interp_intercepts_via_higher_order_bif_apply_fun` proves
/// the pdict + ProcessBifTable intercepts reach an external `fun M:F/A`
/// dispatched through a native HO BIF (`lists:filtermap/2`). This test extends
/// that proof to the synchronous `code:*` intercept family
/// (`dispatch_code_bif`), which the direct `op_call_ext` path threads but the
/// former callback setup path skipped: an external `fun code:is_loaded/1`
/// handed to `lists:filtermap/2` fell through callback setup to module
/// dispatch, autoloaded `code.beam`, and ran its `nif_error` stub (-> `undef`),
/// where C BEAM serves the code lookup.
///
/// `lists:filtermap/2` is one of the HO BIFs DREAM serves natively (not via
/// `lists.beam`), so its callback crosses the native continuation boundary.
/// The fun is `fun code:is_loaded/1`: for an unknown module C BEAM's
/// `code:is_loaded/1` returns `false`, which `filtermap` drops -- so the list
/// is empty. The point is the ABSENCE of the `undef` raise: pre-fix the apply
/// path raised; post-fix the code intercept answers `false` and `filtermap`
/// yields `[]`.
///
/// OTP 29.0.5 oracle:
///   `lists:filtermap(fun code:is_loaded/1, [no_such_mod_xyz])` -> `[]`
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pdict_via_higher_order_bif_apply_fun() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("apply-fun-nonruntime");
    compile(
        &erlc,
        &dir,
        "af_nonruntime",
        "-module(af_nonruntime).\n\
         -export([run/0]).\n\
         run() ->\n\
             lists:filtermap(fun code:is_loaded/1, [no_such_mod_xyz]).\n",
    );
    let value = drive_caller(&dir, "af_nonruntime");
    // [] -- code:is_loaded(no_such_mod_xyz) returned false (dropped by
    // filtermap). The load-bearing assertion is that this did NOT raise undef:
    // the synchronous code intercept fired through the staged CallFunLast
    // callback instead of autoloading code.beam's nif_error stub.
    assert!(
        matches!(value.view(), ReprView::Nil),
        "code:is_loaded(unknown) via filtermap must yield the empty list [] \
         (false dropped), got {value:?} -- a raise here means the code \
         intercept did not reach the external-fun apply path"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Non-runtime intercept families must also be visible from the ordinary
/// dynamic-apply sites, not only from direct `CallExt` and native HO callback
/// application.
///
/// `code:is_loaded/1` is a synchronous `code:*` intercept. If a dynamic site
/// misses that intercept, DREAM autoloads `code.beam` and runs its
/// `nif_error` stub instead of returning `false` for an unknown module.
///
/// The fixture drives every dynamic shape with the module atom passed as a
/// runtime value:
/// - `M:is_loaded/1` in non-tail position -> `Apply`
/// - `tail(M) -> M:is_loaded/1` -> `ApplyLast`
/// - `fun M:is_loaded/1` called directly -> `CallFun2`
/// - `erlang:apply(F, Args)` -> `erlang:apply/2` intercept
/// - `erlang:apply(M, is_loaded, Args)` -> `erlang:apply/3` intercept
#[test]
fn code_intercept_reaches_dynamic_apply_sites() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("dynamic-code-intercepts");
    compile(
        &erlc,
        &dir,
        "dyn_code_intercepts",
        "-module(dyn_code_intercepts).\n\
         -export([run/3]).\n\
         run(M, Args2, Args3) ->\n\
             Apply = M:is_loaded(no_such_mod_apply),\n\
             Tail = tail(M),\n\
             F = fun M:is_loaded/1,\n\
             CallFun = F(no_such_mod_callfun),\n\
             Apply2 = erlang:apply(F, Args2),\n\
             Apply3 = erlang:apply(M, is_loaded, Args3),\n\
             {Apply, Tail, CallFun, Apply2, Apply3}.\n\
         tail(M) -> M:is_loaded(no_such_mod_tail).\n",
    );
    let value = drive_caller_with_args(
        &dir,
        "dyn_code_intercepts",
        vec![
            atom("code"),
            list1(atom("no_such_mod_apply2")),
            list1(atom("no_such_mod_apply3")),
        ],
    );
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected 5-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 5, "result must be a 5-tuple, got {value:?}");
    for (idx, elem) in elems.iter().enumerate() {
        match elem.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "false",
                "dynamic code intercept element {idx} must be false"
            ),
            other => panic!("dynamic code intercept element {idx} must be false, got {other:?}"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// process_limit / port_limit -- OTP-default reporting + `system_limit` cap
// ---------------------------------------------------------------------------
//
// Gate 1 (the v0.6 "no known incompatibilities" gate) flagged a
// process_limit/port_limit mismatch + a production OOM risk (unbounded
// process/port creation with no cap). These tests are the differential proof
// that the gap is closed, against the mise-pinned OTP 29.0.5:
//
//   erlang:system_info(process_limit) -> 1048576  (ERTS_DEFAULT_MAX_PROCESSES = 1<<20)
//   erlang:system_info(port_limit)    ->  524288  (sys_max_files baseline on this host)
//
// and spawning past a lowered `+P` cap raises error:system_limit -- the hard
// cap as a correctness bound (resilience.md) that also bounds the OOM lever.
//
// Live OTP 29.0.5 probe (the oracle for these values):
//   $ erl -noshell -eval \
//       'io:format("~p ~p~n",[erlang:system_info(process_limit),
//                             erlang:system_info(port_limit)]),halt().'
//   1048576 524288
//   $ erl +P 1024 -noshell -eval '... spawn past cap ...'  -> error:system_limit

/// `erlang:system_info(process_limit)` reports OTP's default
/// `ERTS_DEFAULT_MAX_PROCESSES` (1048576), and `system_info(port_limit)`
/// reports DREAM's `PortTable::DEFAULT_MAX_PORTS` (524288, the `sys_max_files`
/// baseline OTP probes at on this host) -- driven end-to-end through the
/// call_ext dispatch path, not the helper in isolation.
#[test]
fn process_and_port_limit_report_otp_defaults() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("proc-port-limit-defaults");

    compile(
        &erlc,
        &dir,
        "limit_defaults",
        "-module(limit_defaults).\n\
         -export([run/0]).\n\
         run() ->\n\
             {erlang:system_info(process_limit), erlang:system_info(port_limit)}.\n",
    );

    let value = drive_caller(&dir, "limit_defaults");
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected {{ProcessLimit, PortLimit}}, got {value:?}");
    };
    assert_eq!(elems.len(), 2);

    // process_limit: OTP ERTS_DEFAULT_MAX_PROCESSES = 1 << 20.
    match elems[0].view() {
        ReprView::Int(n) => assert_eq!(
            n, 1_048_576,
            "process_limit must be OTP default 1048576 (ERTS_DEFAULT_MAX_PROCESSES)"
        ),
        other => panic!("process_limit must be an integer, got {other:?}"),
    }

    // port_limit: DREAM DEFAULT_MAX_PORTS = 524288 (OTP sys_max_files baseline).
    match elems[1].view() {
        ReprView::Int(n) => assert_eq!(
            n, 524_288,
            "port_limit must be 524288 (OTP sys_max_files baseline on this host)"
        ),
        other => panic!("port_limit must be an integer, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Spawning past a lowered `+P` cap raises `error:system_limit` in the caller,
/// matching OTP. The fixture spawns in a loop inside a `try`; once the
/// process-table fills, the next `spawn/1` raises `system_limit`, which the
/// fixture catches and returns as the atom `system_limit`. This is the hard
/// cap as a correctness bound: unbounded process creation can no longer drive
/// the VM into OOM -- it terminates the offending spawn cleanly instead.
///
/// Live OTP 29.0.5 differential: `erl +P 1024` + spawn-past-cap raises
/// `{system_limit, _Stack}` (caught as `error:system_limit`).
#[test]
fn spawn_past_process_limit_raises_system_limit() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("spawn-cap-system-limit");

    // `spawn/1` of a parked fun in a loop, wrapped in try/catch. Once the table
    // is full the next spawn raises error:system_limit; we report the class+
    // reason atom so the assertion below is exact. The recursion is bounded by
    // the cap (the scheduler lowers max_processes below the loop length).
    compile(
        &erlc,
        &dir,
        "spawn_cap",
        "-module(spawn_cap).\n\
         -export([run/0]).\n\
         run() ->\n\
             try loop() of\n\
                 _ -> no_limit\n\
             catch\n\
                 Class:Reason -> {Class, Reason}\n\
             end.\n\
         loop() ->\n\
             spawn(fun() -> receive _ -> ok end end),\n\
             loop().\n",
    );

    // Lower the process limit well below the 50_000-slot drive budget so the
    // cap is hit quickly. The root process + spawned children count toward it.
    let value = drive_caller_with_max_processes(&dir, "spawn_cap", 64);
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected {{Class, Reason}} from the caught spawn cap, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected a {{Class, Reason}} 2-tuple");

    match elems[0].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "error",
            "spawn at the +P cap must raise class 'error'"
        ),
        other => panic!("class must be an atom, got {other:?}"),
    }
    match elems[1].view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "system_limit",
            "spawn at the +P cap must raise reason 'system_limit' (OTP parity)"
        ),
        other => panic!("reason must be the atom 'system_limit', got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A multi-scheduler VM applies one `+P` count across all resident tables.
/// Runtime helpers on idle siblings consume slots, fixed residency cannot
/// create a fresh allowance, and every scheduler reports the same configured
/// limit.
#[test]
fn multi_scheduler_process_limit_counts_every_table() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("multi-scheduler-process-limit");

    compile(
        &erlc,
        &dir,
        "shared_spawn_cap",
        "-module(shared_spawn_cap).\n\
         -export([run/0]).\n\
         run() -> loop(0).\n\
         loop(N) ->\n\
             try spawn(fun() -> receive _ -> ok end end) of\n\
                 _ -> loop(N + 1)\n\
             catch\n\
                 error:Reason -> {erlang:system_info(process_limit), N, Reason}\n\
             end.\n",
    );

    const EXTRA_SLOTS: u32 = 7;
    let (value, configured_limit) =
        drive_caller_with_shared_process_limit(&dir, "shared_spawn_cap", 4, EXTRA_SLOTS);
    let ReprView::Tuple(values) = value.view() else {
        panic!("expected {{Limit, SpawnCount, Reason}}, got {value:?}");
    };
    assert_eq!(values.len(), 3);
    let ReprView::Int(reported_limit) = values[0].view() else {
        panic!("reported limit must be an integer, got {:?}", values[0]);
    };
    assert_eq!(reported_limit, configured_limit as i64);
    let ReprView::Int(spawn_count) = values[1].view() else {
        panic!("spawn count must be an integer, got {:?}", values[1]);
    };
    assert_eq!(
        spawn_count, EXTRA_SLOTS as i64,
        "sibling-resident helpers must consume the same VM-wide +P budget"
    );
    let ReprView::Atom(reason) = values[2].view() else {
        panic!("reason must be an atom, got {:?}", values[2]);
    };
    assert_eq!(reason.atom().as_str(), "system_limit");

    let _ = std::fs::remove_dir_all(&dir);
}
