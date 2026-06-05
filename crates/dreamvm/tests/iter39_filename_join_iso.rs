//! Iter 39 isolation probe: drive `filename:join([CharlistPath])` for the
//! specific path that the iter-3 wedge crashes on (compiler-9.0.4/ebin),
//! using the SAME OTP `.beam` files but WITHOUT going through code_server's
//! init/3 -> add_loader_path -> strip_path. If the crash reproduces here,
//! the failure is in filename:join's IR processing for the input (or a
//! BIF gap thereunder); if it does NOT reproduce, the failure depends on
//! accumulated state from prior strip_path iterations.
//!
//! Lands as a regression net for the reduction-boundary yield bug fix:
//! the dispatcher's slot-yield path used to NOT save `cur_module` into
//! `process.dispatch_module`, so on the next slot's resume `cur_module`
//! reverted to the task's entry module and the dispatcher then indexed
//! the resume IP against the wrong instructions array. Surfaces at
//! exactly 3 cross-module CallExts in a row because by then `fcalls`
//! drops below 0 mid-callee. Skipped cleanly if mise OTP 28.3 is not
//! installed.

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{Repr, Term};

struct SchedAtomLowerer<'a>(&'a AtomTable);

impl AtomLowerer for SchedAtomLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

/// Compile a tiny `iter39_caller.erl` with `erlc` so we have a real `.beam`
/// fixture whose `run/1` body calls `filename:join([Path])`.
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home)
        .join(".local/share/mise/installs/erlang/29.0.1/bin/erlc")
        .to_path_buf();
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let counter = std::sync::atomic::AtomicU64::new(0);
    let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("dreamvm-{tag}-{pid}-{n}"))
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = std::process::Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn charlist(s: &str) -> Term {
    let mut acc = Term(Repr::Nil);
    for ch in s.chars().rev() {
        acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
    }
    acc
}

/// Drive a scheduler until the entry process exits or the run queue drains.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Option<Term> {
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => return Some(value),
            RunResult::Exception(pid, exc) if &pid == entry => {
                eprintln!("[iter39] entry process exception: {exc:?}");
                return None;
            }
            RunResult::Drained => {
                eprintln!("[iter39] run queue drained without entry exiting");
                return None;
            }
            _ => {}
        }
    }
    panic!("[iter39] entry process did not reach a terminal state in 2M slots");
}

#[test]
fn filename_join_isolated_does_not_crash() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.1 erlc not installed");
        return;
    };

    let dir = unique_tmpdir("iter39");
    std::fs::create_dir_all(&dir).unwrap();
    // Mirror code_server:strip_path's shape: a recursive function that for
    // each path in a list does `filename:join([P])` and continues. If the
    // iter-3 wedge depends on the *third* recursive call's filename:join
    // (and isolated `filename:join([P])` works), this drives the bug.
    compile(
        &erlc,
        &dir,
        "iter39_caller",
        "-module(iter39_caller).\n\
         -export([run/1]).\n\
         run(Paths) ->\n\
         \x20   walk(Paths).\n\
         walk([]) -> [];\n\
         walk([P | Rest]) ->\n\
         \x20   J = filename:join([P]),\n\
         \x20   [J | walk(Rest)].\n",
    );

    // Scheduler with all OTP ebins on the code path so filename.beam +
    // dependents (os.beam, etc.) autoload from disk.
    // Use the FULL BIF table so lists:reverse/1 etc. resolve as BIFs --
    // same as the phase3 probe. With a fresh BifTable the autoload path
    // surfaces a different bug (undef on lists:reverse/2) which is
    // unrelated to the iter-3 wedge.
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    let _ = BifTable::new; // keep the import used.
    for ebin in collect_otp_ebin_dirs(&otp_root) {
        sched.code_path_mut().add_pathz(ebin);
    }
    // Also put our tiny caller on the path.
    sched.code_path_mut().add_pathz(dir.clone());

    // Read + lower iter39_caller.beam against the scheduler's atom table.
    let caller_bytes = std::fs::read(dir.join("iter39_caller.beam")).unwrap();
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse caller");
    let caller_module: DreamModule = lower(
        &caller_repr,
        &SchedAtomLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower caller");
    sched.register_module(std::sync::Arc::new(caller_module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    // Pass the same FIRST THREE ebin paths code_server's strip_path would
    // see in alphabetical order: asn1, common_test, compiler. Path 3
    // (compiler) is the iter-3 wedge surface.
    let count: usize = std::env::var("ITER39_PATH_COUNT")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(3);
    let same_path = std::env::var("ITER39_SAME_PATH").is_ok();
    let paths: Vec<&str> = if same_path {
        // All three slots are the SAME path -- proves the crash is
        // iteration-count dependent, not path-content dependent.
        vec!["/home/devuser/.local/share/mise/installs/erlang/29.0.1/lib/asn1-5.5/ebin"]
            .into_iter()
            .cycle()
            .take(count)
            .collect()
    } else {
        vec![
            "/home/devuser/.local/share/mise/installs/erlang/29.0.1/lib/asn1-5.5/ebin",
            "/home/devuser/.local/share/mise/installs/erlang/29.0.1/lib/common_test-1.31/ebin",
            "/home/devuser/.local/share/mise/installs/erlang/29.0.1/lib/compiler-10.0.1/ebin",
        ]
        .into_iter()
        .take(count)
        .collect()
    };
    let mut list = Term(Repr::Nil);
    for p in paths.iter().rev() {
        list = Term(Repr::Cons(Box::new((charlist(p), list))));
    }
    let entry = sched.spawn(
        caller_module,
        EntryPoint {
            function: run_fn,
            args: vec![list],
        },
        SpawnOpts::default(),
    );

    match drive_to_exit(&mut sched, &entry) {
        Some(value) => {
            // Expected: a list of three normalized charlists.
            let rendered = format!("{value}");
            eprintln!("[iter39] walk returned: {rendered}");
            assert!(rendered.starts_with('['), "expected a list, got {rendered}");
        }
        None => panic!(
            "[iter39] filename:join([compiler-9.0.4/ebin]) crashed or wedged \
             in isolation -- the iter-3 bug is INPUT-dependent, not \
             accumulator-state-dependent across strip_path iterations"
        ),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
