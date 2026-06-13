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
//! ## OTP source (pinned 29.0.1)
//!
//! - `erts/preloaded/src/erl_prim_loader.erl:295-299` -- `read_file/1` ->
//!   `check_file_result(read_file, File, client_or_request(read_file, File))`.
//! - `erts/preloaded/src/erl_prim_loader.erl:424-460` -- `check_file_result`
//!   collapses every `{error, Reason}` to the bare `error` atom.
//! - `erts/preloaded/src/erl_prim_loader.erl:640` -- `efile_read_file` ->
//!   `prim_read_file` (the efile loader's whole-file read).
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1. CI provisions mise; locally a
//! developer without `mise` sees a "skip" line and the test exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers (same shape as get_supervised_procs_probe.rs / file_io_server_probe.rs)
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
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

/// Build a charlist Term from a path string (OTP filenames are charlists).
fn charlist(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

/// Drive the scheduler until `entry` exits. A short, BIF-only call -- the
/// budget only needs to cover one external call plus the probe wrapper.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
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

/// Spawn `module:run/1` with `arg`, drive to exit, return the result Term.
fn run_probe(sched: &mut Scheduler, module: &DreamModule, arg: Term) -> Result<Term, String> {
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![arg],
        },
        SpawnOpts::default(),
    );
    drive_to_exit(sched, &entry)
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// `erl_prim_loader:read_file/1` reads a real on-disk file and returns its
/// bytes, and returns the bare `error` atom for a missing path.
#[test]
fn erl_prim_loader_read_file_round_trips_real_bytes() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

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
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower module");
    sched.register_module(Arc::new(module.clone()));

    // 1. Happy path: existing file -> {ok, Bin} with the exact bytes.
    let arg = charlist(&payload_path.to_string_lossy());
    let result = run_probe(&mut sched, &module, arg)
        .expect("erl_prim_loader:read_file/1 must complete on an existing file");

    let read_bytes = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
            ReprView::Atom(a) if a.atom().as_str() == "ok" => match elems[1].view() {
                ReprView::Binary(b) => b.to_vec(),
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
    match result_missing.view() {
        ReprView::Atom(a) if a.atom().as_str() == "error" => {}
        other => panic!(
            "erl_prim_loader:read_file/1 on a missing file must return the bare `error` \
             atom (OTP check_file_result contract), not {other:?}"
        ),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
