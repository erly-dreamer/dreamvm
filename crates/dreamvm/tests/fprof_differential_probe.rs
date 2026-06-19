//! fprof differential probe: run the real OTP `fprof` profiler on DREAM and
//! diff the per-MFA call counts (parsed from `fprof:analyse`'s call-graph
//! report) against the C BEAM oracle.
//!
//! ## What fprof exercises
//!
//! `fprof` (lib/tools/src/fprof.erl, OTP 29.0.1) is the call-graph time
//! profiler. Unlike eprof/cprof (which use `call_time`/`call_count`
//! breakpoints), fprof traces with full call MESSAGES and reconstructs the call
//! tree from them. Its trace setup (`fprof.erl::trace_on/3`) is:
//!
//!   - `erlang:trace_pattern({'_','_','_'}, MS, [local])` with
//!     `MS = [{'_', [], [{message, {{cp, {caller}}}}]}]` -- a LOCAL call-trace
//!     match-spec whose action sets the message's 5th element to
//!     `{cp, CallerMFA}` (the continuation pointer = the caller's MFA, via the
//!     `{caller}` match-spec function).
//!   - `erlang:trace(Pid, true, [{tracer, Tracer}, call, return_to, running,
//!     procs, garbage_collection, arity, timestamp, set_on_spawn])`.
//!   - the call tree is rebuilt from the `{trace_ts, Pid, call, {M,F,A},
//!     {cp, CP}, TS}` and `{trace_ts, Pid, return_to, {M,F,A}, TS}` event
//!     stream (`fprof.erl::tracer_loop` -> `handler/2`).
//!
//! The two trace-layer features this exercises in DREAM:
//!   1. the `{caller}` match-spec action (already supported -- `caller_mfa` in
//!      dreamvm-interp) feeding the `{{cp,{caller}}}` message -> the `{cp, CP}`
//!      call-event annotation rides DREAM's existing match-spec-result (5th
//!      element) path, NOT a VM-native cp field.
//!   2. `return_to` event delivery (emitted by `emit_return_to_event`
//!      from the interpreter's `op_return` path, gated on TRACE_RETURN_TO).
//!   3. trace-message delivery to a DESIGNATED TRACER PROCESS that is not the
//!      caller -- `route_trace_event` -> `deliver_external` routes every emitted
//!      event to the tracer pid recorded on the tracee's PCB, so fprof's tracer
//!      client (which is NOT the process under trace) receives the stream.
//!
//! ## Which fprof trace sink: the tracer-PROCESS path (no file driver)
//!
//! fprof has two trace sinks (`fprof.erl::handle_req(#trace_start{type=...})`):
//!
//!   - `type = file` (what `fprof:apply/3` forces, `{file, "fprof.trace"}`):
//!     opens a `dbg:trace_port(file, Filename)` linked-in `trace_file_drv` PORT
//!     that writes the raw binary trace to disk, later read back by
//!     `fprof:profile({file, F})`. DREAM has the in-VM `trace_ip_drv` (the IP
//!     tracer) and `ram_file_drv`, but NOT `trace_file_drv`; that native
//!     file-trace-driver subsystem is scoped OUT of the trace layer (see the
//!     scoped-remainder note on the test below).
//!
//!   - `type = tracer` (`{tracer, Pid}`): fprof "skips the file step and traces
//!     to a tracer process that does the profiling in runtime"
//!     (`fprof.erl` module doc). `fprof:profile([start])` spawns that in-VM
//!     tracer client (`spawn_link_trace_client` + an ETS table) and returns
//!     `{ok, ProfilerPid}`; `fprof:trace([start, {tracer, ProfilerPid}, ...])`
//!     then routes the live trace stream to it. On `fprof:trace([stop])` the
//!     client receives `end_of_trace` and finalises the profile itself.
//!     `fprof:analyse([{dest, File}])` writes the call-graph report to a PLAIN
//!     file (`file:open` + `io:format`, NOT the trace port).
//!
//! The fixture (`sources/fprof_driver.erl`) drives the tracer-process path, so
//! this probe needs only what DREAM already supports: live trace delivery to a
//! designated tracer process + the `{{cp,{caller}}}` match-spec + `return_to`
//! events + plain `file:open`/`file:consult` for the analysis read-back. No
//! `trace_file_drv` is required.
//!
//! ## One headless-harness accommodation: the progress group leader
//!
//! fprof's tracer client + analyser emit progress chatter ("Reading trace
//! data...", "End of trace!", per-1000-events dots -- `fprof.erl::info/4` /
//! `info_dots/3`) to the GROUP LEADER captured at `fprof:profile([start])` time.
//! Under the bare test scheduler the inherited `user` io-server has no terminal
//! sink, so those `io:format(user, _, _)` requests never get an `{io_reply,_}`
//! and the tracer client would wedge in `TrapWaiting` on the io round-trip. The
//! fixture therefore points its own group leader at a plain FILE io device
//! (`file:open` -> `file_io_server`, which answers the io_server protocol)
//! before profiling and restores it after. This is faithful OTP behaviour --
//! `fprof:profile([start])` documents the group leader as the chatter sink --
//! just with a file leader instead of a shell, which is correct for a headless
//! VM. It is NOT a workaround for any DREAM bug: `io:format` to a real file
//! device is the same path `file_io_server_probe.rs` exercises green.
//!
//! ## Why this is a real differential, not a mock
//!
//! The driver is the committed `fprof_driver.beam` fixture, compiled from
//! `crates/dreamvm-test-fixtures/sources/fprof_driver.erl` against the
//! `mise.toml`-pinned OTP 29.0.1. It loads the *real* OTP `fprof.beam` and runs
//! the full `fprof:profile([start])` -> `fprof:trace` -> `fprof:analyse`
//! pipeline on the DREAM interpreter, then parses the deterministic per-MFA CALL
//! COUNTS (the CNT column) out of the call-graph report. Counts are asserted by
//! value; the ACC/OWN time columns are wall-volatile and dropped by the driver.
//!
//! ## Oracle (C BEAM, OTP 29.0.1)
//!
//! Running the same `fprof_driver:run/1` on stock OTP 29.0.1:
//!
//! ```text
//! 1> fprof_driver:run("/tmp").
//! {go,6,helper,5}
//! ```
//!
//! `go/1` is called 6 times (N=5 down to the `go(0)` base case is 6 calls);
//! `helper/1` 5 times. (`fprof_driver:go(5)` under fprof.)

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared shape from eprof_differential_probe.rs)
// ---------------------------------------------------------------------------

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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Create a unique hermetic tempdir under the system temp root, tagged for this
/// probe. Mirrors `file_io_server_probe.rs::unique_tmpdir`.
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

/// Build an Erlang charlist `Term` (a proper list of byte-valued small ints)
/// from a filesystem path, for passing as the `Dir` argument to
/// `fprof_driver:run/1` (`filename:join(Dir, _)` accepts a charlist).
fn charlist_from_path(p: &Path) -> Term {
    let bytes = p.to_string_lossy();
    bytes.bytes().rev().fold(Term::nil(), |acc, b| {
        Term::cons(Term::int(i64::from(b)), acc)
    })
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
}

fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule =
        dreamvm_ir::lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
            .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module.clone()));
    module
}

/// Drive the scheduler until `entry` exits, returning its exit value.
///
/// A `Drained` result means no process is currently runnable. During the
/// `file:open` / `file:consult` trap windows this is transient: the BIF spawns a
/// blocking task on a tokio worker thread and parks the process; the worker
/// posts a wakeup when the syscall completes. We sleep briefly on each drain so
/// the worker can make progress, and only treat a long unbroken drain streak as
/// a true deadlock (mirrors `file_io_server_probe.rs::drive_to_exit`).
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..5_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("driver exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("driver raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 2_000 {
                    return Err("scheduler drained repeatedly before the driver exited \
                                (no background wakeup arrived -- a trapping BIF, e.g. an \
                                io_server round-trip or file I/O, parked a process that \
                                never re-armed)"
                        .into());
                }
                // Yield to the tokio workers so an in-flight file-I/O trap can
                // complete and post its wakeup.
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 5000000 slots".into())
}

// ---------------------------------------------------------------------------
// Term-decoding helpers
// ---------------------------------------------------------------------------

fn atom_text(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    }
}

fn small_int(t: &Term) -> Option<i64> {
    match t.view() {
        ReprView::Int(n) => Some(n),
        _ => None,
    }
}

fn tuple_to_vec(t: &Term) -> Option<Vec<Term>> {
    match t.view() {
        ReprView::Tuple(elems) => Some(elems.to_vec()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// fprof end-to-end differential: load the real OTP `fprof` module, run the
/// full `profile([start])` -> `trace` -> `analyse` pipeline on DREAM over
/// `fprof_driver:run/1`, and assert the per-MFA CALL COUNTS parsed from the
/// call-graph report match the C BEAM oracle exactly. Time is volatile and is
/// dropped by the driver, so only the deterministic counts are asserted. This
/// exercises the `{caller}` -> `{cp, CP}` call-event annotation, `return_to`
/// delivery, and live trace-message delivery to a designated tracer process --
/// the trace-layer features fprof's tracer-process path depends on.
///
/// SCOPED REMAINDER (not exercised here): fprof's `type = file` trace sink, used
/// by `fprof:apply/3`, opens a `dbg:trace_port(file, _)` linked-in
/// `trace_file_drv` PORT to stream the raw binary trace to disk. DREAM has the
/// in-VM `trace_ip_drv` and `ram_file_drv` linked-in drivers but not
/// `trace_file_drv`; that native file-trace-driver subsystem is out of the
/// trace layer's scope (`docs/crates/dreamvm-trace.md`). This probe drives the
/// `type = tracer` sink instead -- fprof's documented "skip the file step, trace
/// to a tracer process" path -- which needs no `trace_file_drv` and is the
/// faithful in-VM-only fprof pipeline. The file sink is a separate
/// port-subsystem build if a future consumer needs it.
///
/// The scheduler runs inside a multi-thread Tokio runtime so the analysis-file
/// `file:open`/`file:consult` `trap_io` path has a live reactor (mirrors
/// `file_io_server_probe`); the driving loop runs on a scoped thread with a
/// BEAM-sized stack while holding a `Handle::enter()` guard so the port/file
/// BIF path's `Handle::current()` resolves.
#[test]
fn fprof_call_graph_counts_match_otp() {
    // file:open/file:consult trap into blocking tasks that complete on tokio
    // worker threads; a multi-thread runtime is required (current_thread would
    // wedge `block_on` and never poll the spawned tasks).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio multi-thread runtime for fprof probe");
    rt.block_on(async {
        fprof_call_graph_counts_match_otp_inner(tokio::runtime::Handle::current())
    });
}

fn fprof_call_graph_counts_match_otp_inner(rt_handle: tokio::runtime::Handle) {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping fprof differential probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "expected at least one ebin dir under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Boot kernel + AC so code:ensure_loaded / autoload work for fprof + deps.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let boot = BootScript {
        name: "fprof_differential_probe".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    };
    BootExecutor::new(&mut sched)
        .run(&boot)
        .expect("kernel boot must succeed before the fprof probe");

    // Preload the driver fixture (fprof + tools deps autoload from the OTP path).
    let driver_mod = preload_bytes(
        &mut sched,
        "fprof_driver",
        dreamvm_test_fixtures::fixture_bytes("fprof_driver"),
    );

    // Hermetic tempdir for fprof's analysis file (the only filesystem the
    // tracer-process path touches -- `fprof:analyse([{dest, File}])` then
    // `file:consult(File)`). Removed on exit.
    let tmpdir = unique_tmpdir("fprof");
    let dir_arg = charlist_from_path(&tmpdir);

    // Drive on the `block_on` thread itself (not a separate scoped thread) so
    // file-I/O trap wakeups, which re-arm the parked process via the tokio
    // runtime entered by `block_on`, are observed by the same scheduler loop.
    // The `rt_handle` guard is held for the lifetime of the drive so the
    // port/file BIF path's `Handle::current()` resolves; this mirrors
    // `file_io_server_probe.rs`, which drives directly inside `block_on`.
    let _enter = rt_handle.enter();
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        driver_mod,
        EntryPoint {
            function: run_fn,
            args: vec![dir_arg],
        },
        SpawnOpts::default(),
    );
    let result: Result<Term, String> = drive_to_exit(&mut sched, &entry);

    let _ = std::fs::remove_dir_all(&tmpdir);

    let report = result.unwrap_or_else(|e| {
        panic!(
            "fprof_driver:run/1 failed on DREAM (fprof's tracer-process path \
             relies on the {{caller}} match-spec -> {{cp, CP}} call annotation, \
             return_to delivery, and trace delivery to a designated tracer \
             process):\n  {e}"
        );
    });

    // Expected C BEAM oracle (OTP 29.0.1): {go, 6, helper, 5}.
    let top = tuple_to_vec(&report)
        .unwrap_or_else(|| panic!("run/1 must return a 4-tuple; got {report:?}"));
    assert_eq!(
        top.len(),
        4,
        "fprof_driver:run/1 must return {{go, GoCount, helper, HelperCount}}; got {top:?}"
    );

    assert_eq!(
        atom_text(&top[0]).as_deref(),
        Some("go"),
        "tuple element 1 must be the atom `go`; got {:?}",
        top[0]
    );
    assert_eq!(
        small_int(&top[1]),
        Some(6),
        "go/1 fprof call count must be 6 (matching C BEAM oracle); got {:?}",
        top[1]
    );
    assert_eq!(
        atom_text(&top[2]).as_deref(),
        Some("helper"),
        "tuple element 3 must be the atom `helper`; got {:?}",
        top[2]
    );
    assert_eq!(
        small_int(&top[3]),
        Some(5),
        "helper/1 fprof call count must be 5 (matching C BEAM oracle); got {:?}",
        top[3]
    );
}
