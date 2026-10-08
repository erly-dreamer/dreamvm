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
//! drops below 0 mid-callee. The probe skips cleanly when OTP is unavailable.

mod support;

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::{RunResult, Scheduler, SpawnOpts};
use erly_etf::Term as EtfTerm;

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

/// Compile a tiny `iter39_caller.erl` with `erlc` so we have a real `.beam`
/// fixture whose `run/1` body calls `filename:join([Path])`.
fn erlc_path(otp_root: &Path) -> PathBuf {
    support::otp_executable(otp_root, "erlc")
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

fn charlist(s: &str) -> EtfTerm {
    EtfTerm::List {
        elements: s.chars().map(|ch| EtfTerm::Integer(ch as i32)).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

/// Drive a scheduler until the entry process exits or the run queue drains.
fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Option<EtfTerm> {
    let mut idle_parks = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry => {
                return Some(dreamvm_etf::owned_to_etf(value).expect("portable filename result"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                eprintln!("[iter39] entry process exception: {exc:?}");
                return None;
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                if idle_parks > 500 {
                    eprintln!("[iter39] scheduler stayed idle for five seconds");
                    return None;
                }
            }
            _ => idle_parks = 0,
        }
    }
    panic!("[iter39] entry process did not reach a terminal state in 2M slots");
}

#[test]
fn filename_join_isolated_does_not_crash() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let erlc = erlc_path(&otp_root);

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
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    let _ = BifTable::new; // keep the import used.
    for ebin in collect_otp_ebin_dirs(&otp_root) {
        sched.code_path_mut().add_pathz(ebin);
    }
    // Also put our tiny caller on the path.
    sched.code_path_mut().add_pathz(dir.clone());

    // Read + lower iter39_caller.beam against the scheduler's atom table.
    let caller_bytes = std::fs::read(dir.join("iter39_caller.beam")).unwrap();
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse caller");
    let caller_module: DreamModule = lower(&caller_repr, &BifTable::new()).expect("lower caller");
    let caller_module = sched
        .activate_portable_module(std::sync::Arc::new(caller_module))
        .expect("portable test caller activates");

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
        vec!["/opt/otp/lib/asn1-5.5/ebin"]
            .into_iter()
            .cycle()
            .take(count)
            .collect()
    } else {
        vec![
            "/opt/otp/lib/asn1-5.5/ebin",
            "/opt/otp/lib/common_test-1.31/ebin",
            "/opt/otp/lib/compiler-10.0.1/ebin",
        ]
        .into_iter()
        .take(count)
        .collect()
    };
    let list = EtfTerm::List {
        elements: paths.iter().map(|path| charlist(path)).collect(),
        tail: Box::new(EtfTerm::Nil),
    };
    let entry_point = sched
        .prepare_selected_direct_entry(run_fn, &[list])
        .expect("portable filename paths argument");
    let entry = sched.spawn_activated_module(caller_module, entry_point, SpawnOpts::default());

    match drive_to_exit(&mut sched, &entry) {
        Some(value) => {
            // Expected: a list of three normalized charlists.
            let rendered = format!("{value:?}");
            eprintln!("[iter39] walk returned: {rendered}");
            assert!(
                matches!(value, EtfTerm::List { .. } | EtfTerm::Nil),
                "expected a list, got {rendered}"
            );
        }
        None => panic!(
            "[iter39] filename:join([compiler-9.0.4/ebin]) crashed or wedged \
             in isolation -- the iter-3 bug is INPUT-dependent, not \
             accumulator-state-dependent across strip_path iterations"
        ),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
