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
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/28.3/bin/erlc");
    erlc.is_file().then_some(erlc)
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

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Build a scheduler with `dir` on the code path, lower + register
/// `<caller>.beam` against the scheduler's atom table, spawn `caller:run()`,
/// and drive to completion. Returns the entry pid's exit value.
fn drive_caller(dir: &Path, caller: &str) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(std::sync::Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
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
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 2000 slots")
}

/// `erlang:module_loaded/1` returns `true` for a registered module and
/// `false` for an unknown one. Exercised through the call_ext dispatch
/// path -- the same path the OTP init primLoad loop uses.
#[test]
fn erlang_module_loaded_resolves_through_call_ext() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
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
    match &value.0 {
        Repr::Tuple(elems) if elems.len() == 2 => match (&elems[0].0, &elems[1].0) {
            (Repr::Atom(a), Repr::Atom(b)) => {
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
        eprintln!("skipping: mise OTP 28.3 not installed");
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
    let Repr::Tuple(elems) = &value.0 else {
        panic!("expected 5-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 5);

    // otp_release: charlist starting "28"
    match &elems[0].0 {
        Repr::Cons(_) => {} // charlist
        Repr::Nil => panic!("otp_release must be a non-empty charlist"),
        other => panic!("otp_release must be a charlist, got {other:?}"),
    }

    // wordsize: positive small int (4 or 8)
    match &elems[1].0 {
        Repr::Int(n) => assert!(*n == 4 || *n == 8, "wordsize must be 4 or 8, got {n}"),
        other => panic!("wordsize must be int, got {other:?}"),
    }

    // schedulers: 1 (DREAM is single-scheduler at v0.5)
    match &elems[2].0 {
        Repr::Int(n) => assert_eq!(*n, 1, "schedulers must be 1, got {n}"),
        other => panic!("schedulers must be int, got {other:?}"),
    }

    // scheduler_id: 1
    match &elems[3].0 {
        Repr::Int(n) => assert_eq!(*n, 1, "scheduler_id must be 1, got {n}"),
        other => panic!("scheduler_id must be int, got {other:?}"),
    }

    // os_type: {unix|nt|..., family}
    match &elems[4].0 {
        Repr::Tuple(t) if t.len() == 2 => match (&t[0].0, &t[1].0) {
            (Repr::Atom(_), Repr::Atom(_)) => {}
            _ => panic!("os_type must be {{atom, atom}}, got {value:?}"),
        },
        _ => panic!("os_type must be 2-tuple"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:system_info/1` with an unrecognised key falls through to the
/// bif_table, which has no entry, so the dispatch raises `undef`. The
/// process exits abnormally; the test asserts on the exception class.
#[test]
fn erlang_system_info_unknown_key_falls_through_to_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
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
                 error:undef -> caught_undef\n\
             end.\n",
    );

    let value = drive_caller(&dir, "erlang_runtime_sysinfo_unknown");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "caught_undef",
            "unknown system_info key must raise undef, got {value:?}"
        ),
        other => panic!("expected caught_undef atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
