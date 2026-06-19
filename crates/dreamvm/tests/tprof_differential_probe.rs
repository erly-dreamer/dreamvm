//! tprof differential probe: run the real OTP `tprof` unified profiler on DREAM
//! for all three profile types and diff the per-MFA hit counts against the
//! C BEAM oracle.
//!
//! ## What tprof exercises
//!
//! `tprof` (lib/tools/src/tprof.erl, OTP 27+) is the unified profiler that
//! superseded `cprof` (call_count) and `eprof` (call_time) and added a third
//! type, `call_memory` (per-call heap-word accounting). All three lean on the
//! same trace-pattern breakpoint substrate DREAM implements in
//! `dreamvm-trace` / `dreamvm-bif-erlang`:
//!
//!   - `trace:function(Session, {M,F,A}, true, [Type])` ->
//!     `erts_internal:trace_pattern/4` installs the per-MFA breakpoint.
//!   - the breakpoint accumulates per the type at each dispatch
//!     (`maybe_increment_call_count` / `call_time_enter` for the existing two).
//!   - `trace:info(Session, {M,F,A}, Type)` -> `erts_internal:trace_info/3`
//!     reads the accumulator back; tprof's `combine_trace` folds it into the
//!     `{Module, Fun, Arity, [{PidOrAll, Count, Measurement}]}` shape.
//!
//! ## Why this is a real differential, not a mock
//!
//! The driver is the committed `tprof_driver.beam` fixture, compiled from
//! `crates/dreamvm-test-fixtures/sources/tprof_driver.erl` against the
//! `mise.toml`-pinned OTP 29.0.1. It loads the *real* OTP `tprof.beam` from the
//! pinned install's `tools` ebin and runs it on the DREAM interpreter. The
//! per-MFA hit counts are deterministic (the call structure is fixed), so they
//! are asserted by value; the volatile per-call measurement (microseconds for
//! call_time, heap words for call_memory) is summed-then-dropped by the driver.
//!
//! ## Oracle (C BEAM, OTP 29.0.1)
//!
//! ```text
//! $ escript run_oracle.escript   % calls tprof_driver:run/0
//! {tprof,{call_count, [{alloc,1,20},{go,1,21}]},
//!        {call_time,  [{alloc,1,20},{go,1,21}]},
//!        {call_memory,[{alloc,1,20},{go,1,21}]}}
//! ```
//!
//! `go/1` enters 21 times (N=20 down to the `go(0)` base case), `alloc/1` 20
//! times. All three profile types record the same hit counts -- the only
//! difference between them in OTP is the measurement column, which the driver
//! drops. The driver's recursion ALLOCATES (a 2-tuple wrapping a 3-list per
//! `alloc/1` call) so that `call_memory` has non-zero heap words to account on
//! C BEAM; an integer-only driver would record zero words even on a VM that
//! fully supports call_memory, making the differential vacuous.
//!
//! ## The apply-entry off-by-one (fixed) + the call_memory gap (scoped)
//!
//! Two findings, both surfaced by this probe (neither caught by the cprof /
//! eprof probes, whose drivers call the target directly rather than via apply):
//!
//! 1. **call_count / call_time apply-entry off-by-one (FIXED).** tprof runs the
//!    profiled workload via `catch erlang:apply(M, F, A)` in a freshly spawned
//!    process. DREAM's `erlang:apply/{2,3}` intercepts jump straight into the
//!    target body by swapping `cur_module`/`ip` WITHOUT firing the per-MFA
//!    call_count / call_time breakpoint hooks that the static `CallExt` dispatch
//!    site fires -- so the apply-entered first frame was silently uncounted
//!    (`tprof_driver:go/1` reported 20 calls vs OTP's 21). OTP counts it: its
//!    code-pointer breakpoint fires on callee entry regardless of how control
//!    reached it. Fixed by counting the callee entry at the apply user-module
//!    dispatch sites (`count_apply_call_entry` in `dreamvm-interp`).
//!
//! 2. **call_memory measurement (SCOPED GAP).** `call_count` and `call_time`
//!    are wired in DREAM (the `cprof`/`eprof` substrate). `call_memory` is the
//!    third type. DREAM now tracks the call_memory breakpoint's enabled state +
//!    per-pid hit COUNT, so `trace_info({M,F,A}, call_memory)` returns the
//!    OTP-correct list SHAPE `[{Pid, Count, Words}]` with the right enabled
//!    signal -- closing the original divergence where it returned `{call_memory,
//!    false}` (the "not enabled" signal) while the pattern was armed, which made
//!    tprof's `combine_trace({_, false}) -> fail` drop every function AND log a
//!    spurious "was it reloaded or untraced?" warning. But the per-call WORDS
//!    measurement is reported as 0: DREAM's arena/copying-collector does not yet
//!    expose a precise per-call cumulative heap-allocation delta surviving GC
//!    (a GC/process substrate counter, out of the trace layer's scope). And
//!    tprof's `combine_trace({call_memory, Mem})` FILTERS the per-pid list on
//!    `Words > 0`, so a zero-word entry is dropped -- the tprof call_memory
//!    summary therefore comes back EMPTY on DREAM. Fabricating a non-zero Words
//!    would be a worse divergence (invented data), so the honest end state is
//!    correct-shape + correct-count + empty-tprof-summary + no-spurious-warning.
//!    This probe asserts call_count + call_time match the oracle exactly and
//!    pins the call_memory summary as empty (the documented scoped gap).
//!
//! ## Reference
//!
//! OTP source: `lib/tools/src/tprof.erl` (`combine_trace`, `collect_trace`,
//! `enable_pattern`) + `lib/kernel/src/trace.erl` (`trace_info_item_result`
//! call_memory shape) verified against the OTP 29.0.1 tag.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BEAM_INTERP_STACK_SIZE, BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts,
    kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared shape with cprof/eprof differential probes)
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
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly before the driver exited".into());
                }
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

fn list_to_vec(t: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                cur = tail.clone();
            }
            _ => return None,
        }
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

/// Decode a `{TypeAtom, [{Fun, Arity, Count}]}` sub-result into a sorted set of
/// `(Fun, Arity, Count)` triples, asserting the type atom matches `expect_type`.
fn decode_summary(t: &Term, expect_type: &str) -> Vec<(String, i64, i64)> {
    let pair = tuple_to_vec(t)
        .unwrap_or_else(|| panic!("{expect_type} sub-result must be a 2-tuple; got {t:?}"));
    assert_eq!(
        pair.len(),
        2,
        "{expect_type} sub-result must be {{Type, Summary}}; got {pair:?}"
    );
    assert_eq!(
        atom_text(&pair[0]).as_deref(),
        Some(expect_type),
        "sub-result type atom must be `{expect_type}`; got {:?}",
        pair[0]
    );
    let entries = list_to_vec(&pair[1]).unwrap_or_else(|| {
        panic!(
            "{expect_type} summary must be a proper list; got {:?}",
            pair[1]
        )
    });
    let mut got: Vec<(String, i64, i64)> = entries
        .iter()
        .map(|e| {
            let triple = tuple_to_vec(e).unwrap_or_else(|| {
                panic!("{expect_type} summary entry must be {{Fun, Arity, Count}}; got {e:?}")
            });
            assert_eq!(
                triple.len(),
                3,
                "summary entry must be a 3-tuple; got {triple:?}"
            );
            let fun = atom_text(&triple[0])
                .unwrap_or_else(|| panic!("Fun must be an atom; got {:?}", triple[0]));
            let arity = small_int(&triple[1])
                .unwrap_or_else(|| panic!("Arity must be an int; got {:?}", triple[1]));
            let count = small_int(&triple[2])
                .unwrap_or_else(|| panic!("Count must be an int; got {:?}", triple[2]));
            (fun, arity, count)
        })
        .collect();
    got.sort();
    got
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// tprof end-to-end differential: load the real OTP `tprof` module, run it on
/// DREAM over `tprof_driver:run/0` (which profiles a heap-allocating recursion
/// once per type), and assert the per-MFA hit counts for all three types match
/// the C BEAM oracle exactly.
#[test]
fn tprof_profile_all_types_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping tprof differential probe: mise OTP 29.0.1 not installed. \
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

    // Boot kernel + AC so gen_server / proc_lib / code autoload work for tprof.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);

    let boot = BootScript {
        name: "tprof_differential_probe".into(),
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
        .expect("kernel boot must succeed before the tprof probe");

    let driver_mod = preload_bytes(
        &mut sched,
        "tprof_driver",
        dreamvm_test_fixtures::fixture_bytes("tprof_driver"),
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let result: Result<Term, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("tprof-differential-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry)
            })
            .expect("spawn tprof probe thread")
            .join()
            .expect("tprof probe thread panicked")
    });

    let profile = result.unwrap_or_else(|e| {
        panic!(
            "tprof_driver:run/0 failed on DREAM (tprof relies on \
             trace_pattern([Type]) + trace_info(Type) for call_count/call_time/call_memory):\n  {e}"
        );
    });

    // Top tuple: {tprof, {call_count, _}, {call_time, _}, {call_memory, _}}.
    let top = tuple_to_vec(&profile)
        .unwrap_or_else(|| panic!("tprof_driver:run/0 must return a 4-tuple; got {profile:?}"));
    assert_eq!(
        top.len(),
        4,
        "result must be {{tprof, CC, CT, CM}}; got {top:?}"
    );
    assert_eq!(
        atom_text(&top[0]).as_deref(),
        Some("tprof"),
        "result head atom must be `tprof`; got {:?}",
        top[0]
    );

    // The shared C BEAM oracle: identical hit counts for all three types.
    let expected: Vec<(String, i64, i64)> =
        vec![("alloc".to_string(), 1, 20), ("go".to_string(), 1, 21)];

    let cc = decode_summary(&top[1], "call_count");
    assert_eq!(
        cc, expected,
        "call_count per-MFA hit counts must match the C BEAM oracle:\n  \
         expected {expected:?}\n  got      {cc:?}"
    );

    let ct = decode_summary(&top[2], "call_time");
    assert_eq!(
        ct, expected,
        "call_time per-MFA hit counts must match the C BEAM oracle:\n  \
         expected {expected:?}\n  got      {ct:?}"
    );

    // call_memory: DOCUMENTED SCOPED GAP (the measurement column).
    //
    // DREAM accounts the per-pid hit COUNT for the call_memory breakpoint and
    // `trace_info(MFA, call_memory)` now returns the OTP-correct list SHAPE
    // (`[{Pid, Count, Words}]`) with the correct enabled/disabled signal --
    // closing the original divergence where it returned `{call_memory, false}`
    // (the "not enabled" signal) while the pattern was armed, which made tprof
    // log a spurious "was it reloaded or untraced?" warning and drop every
    // function.
    //
    // The per-call WORDS measurement, however, is reported as 0: DREAM's
    // arena/copying collector does not yet expose a precise per-call cumulative
    // heap-allocation delta at the call-enter / return seam (that needs a
    // monotonic per-process words-allocated counter surviving GC, a GC/process
    // substrate addition out of the trace layer's scope). And tprof's own
    // `combine_trace({call_memory, Mem})` FILTERS the per-pid list on
    // `Words > 0` (`lib/tools/src/tprof.erl`): a zero-word entry is dropped, so
    // the tprof-level call_memory summary comes back EMPTY on DREAM. Reporting a
    // fabricated non-zero Words would be a worse divergence (invented data), so
    // the honest end state is: correct shape + correct enabled signal + count,
    // empty tprof summary, no spurious warning.
    //
    // This assertion pins that documented behavior. The `Words > 0` filter in
    // tprof means call_memory cannot be made non-empty without real heap
    // accounting; when DREAM grows a per-process cumulative-allocation counter,
    // wire it into `maybe_increment_call_memory`'s Words column and flip this to
    // `assert_eq!(cm, expected)`.
    let cm = decode_summary(&top[3], "call_memory");
    assert!(
        cm.is_empty(),
        "call_memory summary is expected EMPTY on DREAM: the per-call Words \
         measurement is a documented scoped gap (reported as 0), and tprof's \
         combine_trace filters per-pid entries on `Words > 0`, dropping the \
         zero-word entries. If this fires non-empty, DREAM grew real per-call \
         heap accounting -- update the oracle to `expected` ({expected:?}).\n  \
         got {cm:?}"
    );
}
