//! Probe: `erl_prim_loader:read_file/1` reads a real file on DREAM's code path.
//!
//! ## What this proves (the release_handler R-series P1 gate)
//!
//! The relup `load_object_code` instruction
//! (`release_handler_1.erl:312`) reads `.beam` bytes from disk via
//! `erl_prim_loader:read_file/1`. Before any relup chunk can land, that
//! primitive must work on DREAM's actual interpreter code path -- not just as
//! a Rust-level BIF unit test, but driven through real `.beam` dispatch the way
//! `release_handler_1` invokes it.
//!
//! OTP runs `erl_prim_loader` as a named gen_server spawned at emulator start;
//! every `erl_prim_loader:read_file/1` call is a request/reply against that
//! process. DREAM does not spawn it. Instead, `erl_prim_loader:read_file/1` is
//! a registered BIF (`dreamvm-bif-file::bif_erl_prim_loader_read_file_1`) that
//! delegates to `prim_file:read_file/1` and downgrades any `{error, Posix}` to
//! the bare `error` atom -- exactly the contract OTP's `check_file_result`
//! produces (`erl_prim_loader.erl:298,424`). The interpreter's CallExt dispatch
//! resolves the BIF table *after* the `erl_prim_loader` intercept returns
//! `None` for `read_file/1` (the intercept has no `read_file` arm), so the call
//! lands on the registered BIF rather than deadlocking on the missing named
//! process.
//!
//! This probe drives that path end to end: a real `.beam` module compiled by
//! the pinned OTP `erlc` calls `erl_prim_loader:read_file/1` on a file written
//! to disk, and we assert the returned `{ok, Bin}` binary equals the bytes on
//! disk (and that a missing path returns the bare `error` atom).
//!
//! ## OTP source (pinned 29.0.5)
//!
//! - `erts/preloaded/src/erl_prim_loader.erl:295-299` -- `read_file/1` ->
//!   `check_file_result(read_file, File, client_or_request(read_file, File))`.
//! - `erts/preloaded/src/erl_prim_loader.erl:424-460` -- `check_file_result`
//!   collapses every `{error, Reason}` to the bare `error` atom.
//! - `erts/preloaded/src/erl_prim_loader.erl:640` -- `efile_read_file` ->
//!   `prim_read_file` (the efile loader's whole-file read).
//!
//! ## Skips when OTP is unavailable
//!
//! OTP discovery uses `DREAM_OTP_ROOT` or `erl` on `PATH`.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason, SpawnOpts};
use erly_etf::Term as EtfTerm;

// ---------------------------------------------------------------------------
// Helpers (same shape as get_supervised_procs_probe.rs / file_io_server_probe.rs)
// ---------------------------------------------------------------------------

fn otp_root() -> Option<PathBuf> {
    support::otp_root(file!())
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    support::otp_executable(otp_root, "erlc")
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    support::otp_ebin_dirs(otp_root)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

/// Build a portable charlist from a path string (OTP filenames are charlists).
fn charlist(s: &str) -> EtfTerm {
    EtfTerm::List {
        elements: s.chars().map(|ch| EtfTerm::Integer(ch as i32)).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

/// Drive the scheduler until `entry` exits. A short, BIF-only call -- the
/// budget only needs to cover one external call plus the probe wrapper.
fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<EtfTerm, String> {
    let mut consecutive_drains = 0;
    let mut parked_ms = 0u32;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string());
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                // `Drained` means "nothing runnable right now", NOT "nothing
                // left to do": `read_file/1` traps to the blocking pool, so
                // the entry process is parked `TrapWaiting` while the host
                // read is in flight and the run queue is legitimately empty.
                // Park for the completion the way the production drive loop
                // does (`run_entry`'s `park_for_io` arm) instead of charging
                // the deadlock budget -- a spin count cannot tell in-flight
                // host I/O from a real deadlock, and burns through 10 slots
                // in microseconds.
                if parked_ms < 5_000 && sched.park_for_pending_trap(1) {
                    parked_ms += 1;
                    continue;
                }
                consecutive_drains += 1;
                if consecutive_drains > 10 {
                    return Err("scheduler drained: erl_prim_loader:read_file/1 never \
                                returned (the missing-named-process deadlock the BIF \
                                intercept is meant to prevent)"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("entry process did not reach a terminal state in 200000 slots".into())
}

/// Spawn `module:run/1` with a portable argument and return its ETF result.
fn run_probe(
    sched: &mut Scheduler,
    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    arg: EtfTerm,
) -> Result<EtfTerm, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry_point = sched
        .prepare_selected_direct_entry(run_fn, &[arg])
        .expect("prepare selected file path argument");
    let entry = sched.spawn_activated_module(module.clone(), entry_point, SpawnOpts::default());
    drive_to_exit(sched, &entry)
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `erl_prim_loader:read_file/1` reads a real on-disk file and returns its
/// bytes, and returns the bare `error` atom for a missing path.
#[test]
fn erl_prim_loader_read_file_round_trips_real_bytes() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let erlc = erlc_path(&otp_root);
    let ebins = otp_ebin_dirs(&otp_root);

    let dir = unique_tmpdir("erl-prim-loader-read-file");

    // Probe module: calls OTP's `erl_prim_loader:read_file/1` on DREAM's
    // interpreter. The single external call exercises the exact dispatch path
    // `release_handler_1:load_object_code` uses to read .beam bytes.
    compile(
        &erlc,
        &dir,
        "erl_prim_loader_read_file_probe",
        "-module(erl_prim_loader_read_file_probe).\n\
         -export([run/1]).\n\
         run(File) ->\n\
             erl_prim_loader:read_file(File).\n",
    );

    // Payload file: arbitrary bytes including a NUL and a non-ASCII byte to
    // prove the read is binary-clean, not charlist/latin1-mangled.
    let payload: &[u8] = b"DREAM erl_prim_loader read_file probe\x00\xffEND";
    let payload_path = dir.join("payload.bin");
    std::fs::write(&payload_path, payload).expect("write payload");

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes =
        std::fs::read(dir.join("erl_prim_loader_read_file_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(&repr, &dreamvm::build_bif_table()).expect("lower module");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    // 1. Happy path: existing file -> {ok, Bin} with the exact bytes.
    let arg = charlist(&payload_path.to_string_lossy());
    let result = run_probe(&mut sched, &module, arg)
        .expect("erl_prim_loader:read_file/1 must complete on an existing file");

    let read_bytes = match &result {
        EtfTerm::Tuple(elems) if elems.len() == 2 => match &elems[0] {
            EtfTerm::Atom(a) if a.as_str() == "ok" => match &elems[1] {
                EtfTerm::Binary(b) => b.to_vec(),
                other => panic!("read_file ok payload must be a binary; got {other:?}"),
            },
            other => panic!(
                "erl_prim_loader:read_file/1 on an existing file must return {{ok, Bin}}; \
                 got tag {other:?} (result {result:?})"
            ),
        },
        other => panic!(
            "erl_prim_loader:read_file/1 must return {{ok, Bin}} for an existing file; \
             got {other:?}"
        ),
    };
    assert_eq!(
        read_bytes, payload,
        "erl_prim_loader:read_file/1 must return the exact on-disk bytes (binary-clean)"
    );

    // 2. Error path: a non-existent file -> the bare `error` atom (NOT
    //    {error, enoent}). This is the `check_file_result` contract OTP's
    //    callers (release_handler_1, code_server) pattern-match against.
    let missing = dir.join("does-not-exist.bin");
    let arg_missing = charlist(&missing.to_string_lossy());
    let result_missing = run_probe(&mut sched, &module, arg_missing)
        .expect("erl_prim_loader:read_file/1 must complete on a missing file");
    match &result_missing {
        EtfTerm::Atom(a) if a.as_str() == "error" => {}
        other => panic!(
            "erl_prim_loader:read_file/1 on a missing file must return the bare `error` \
             atom (OTP check_file_result contract), not {other:?}"
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
