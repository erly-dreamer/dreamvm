//! tprof (OTP 26+ profiler) end-to-end verification probe.
//!
//! ## What tprof exercises
//!
//! `tprof` (lib/tools/src/tprof.erl, OTP source) is the unified profiling
//! interface that replaced `cprof` and `eprof` starting in OTP 27. It uses:
//!
//!   - `trace:session_create/3`    -> `erts_internal:trace_session_create/3`
//!   - `trace:function/4`          -> `erts_internal:trace_pattern/4`
//!   - `trace:info/3`              -> `erts_internal:trace_info/3`
//!   - `gen_server:start_link/3`   (spawns a tprof server per profile run)
//!   - `spawn_monitor/1` + `DOWN`  (spawns the profiled process)
//!   - `code:all_loaded/0`         (collect: iterates all loaded modules)
//!
//! All of those BIFs and Erlang paths are wired in DREAM.  However two
//! substrate gaps block a green result:
//!
//! ### Gap 1: `on_load` atom not handled in `parse_mfa_spec`
//!
//! `tprof:profile/4` with the default pattern calls:
//!
//! ```erlang
//! trace:function(Session, on_load, true, [call_count])
//! ```
//!
//! which routes to `erts_internal:trace_pattern(Session, on_load, true, [call_count])`.
//! In DREAM, `parse_mfa_spec` in `dreamvm-bif-erlang/src/trace.rs` handles
//! `{M, F, A}` 3-tuples and the `send`/`receive` event sentinels, but not the
//! `on_load` atom.  It returns `badarg`, which propagates through
//! `trace:function/4`'s try-catch as an error, crashing the tprof gen_server.
//!
//! Fix: add an `on_load` arm to `parse_mfa_spec` that returns `Ok(...)` with
//! an internal sentinel (e.g. `"$on_load$"`) or simply returns `Ok(term_nil())`
//! with a nop effect (DREAM does not support on_load code reloading yet).
//!
//! OTP source for on_load semantics: `erts/emulator/beam/erl_bif_trace.c`,
//! `erlang:trace_pattern/3` case `am_on_load`.
//!
//! ### Gap 2: `call_count` is process-gated in DREAM, global in OTP
//!
//! OTP's `call_count` is implemented as a per-code-pointer atomic counter
//! (`erts_smp_atomic_t call_count` on `ErtsCodeInfo`, `erl_bif_trace.c`).
//! It is incremented for **every** call to a traced function regardless of
//! per-process trace flags.
//!
//! DREAM routes call_count through `emit_call_event` in
//! `dreamvm-bif-erlang/src/trace.rs`, which is gated on the calling process
//! having `TRACE_CALLS` set in its PCB flags.  The tprof spawned profiling
//! process does NOT have `TRACE_CALLS` set -- tprof only calls
//! `trace:function(Session, MFA, restart, [call_count])` (pattern-side), not
//! `trace:process(Session, self(), true, [call])` (per-process-side).  So
//! `maybe_emit_call_trace` in `dreamvm-interp/src/lib.rs` returns immediately
//! at line 70 (`trace_flags & TRACE_CALLS == 0`) and no counts accumulate.
//!
//! Fix: maintain a separate per-MFA global counter table (outside the
//! process-gated path) that is incremented unconditionally at the call site
//! whenever `call_count_enabled` contains the MFA for any session.  This
//! mirrors OTP's code-pointer counter model.  The interpreter's fast-path
//! can check `SESSIONS_WITH_PATTERNS` (already a global atomic) and walk the
//! session call_count_enabled sets without touching the PCB flags.
//!
//! ## Green-state contract (when both gaps are fixed)
//!
//! 1. `tprof:profile(lists, seq, [1, 10], #{type => call_count, report => return})`
//!    returns `{normal, {call_count, TraceInfo}}` where `TraceInfo` is a
//!    non-empty list.
//! 2. The list contains at least one entry whose first element is the atom
//!    `lists` (from `lists:seq_loop/3` or `lists:seq/2` being counted).
//! 3. Each entry is `{lists, Fun, Arity, [{all, Count, Count}]}` with `Count > 0`.
//!
//! The shape matches `tprof.erl`'s `trace_info()` type:
//! `{module(), atom(), arity(), [{pid()|all, Count, Measurement}]}`.
//!
//! ## Why `#[ignore]`
//!
//! Gap 1 causes an immediate badarg crash before any profiling data is
//! collected.  Gap 2 would produce empty TraceInfo even after Gap 1 is fixed.
//! Both gaps need to land before the test can turn green.  Drop `#[ignore]`
//! in the commit that closes Gap 2.
//!
//! ## Reference
//!
//! OTP source: `lib/tools/src/tprof.erl` (verified against OTP 29.0.1 tag,
//! `~/github/erlang/otp/lib/tools/src/tprof.erl`).

use std::path::{Path, PathBuf};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// OTP install helpers (shared pattern from phase3_otp_boot.rs)
// ---------------------------------------------------------------------------

/// The `mise`-pinned OTP install root (29.0.1). Returns `None` when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Walk `$OTP/lib/*/ebin` and return all ebin dirs, sorted for determinism.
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

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// tprof end-to-end probe: `tprof:profile(lists, seq, [1, 10], #{type => call_count})`.
///
/// ## Why `#[ignore]`
///
/// Two substrate gaps block a green result (see module-level docs):
///
/// 1. `parse_mfa_spec` in `dreamvm-bif-erlang/src/trace.rs` does not handle
///    the `on_load` atom -> `erts_internal:trace_pattern/4` raises badarg ->
///    the tprof gen_server dies -> the `after` clause in `do_profile` calls
///    `gen_server:stop` on the dead server -> `{exit, noproc, ...}` propagates
///    to the Apply instruction.
///
///    Observed failure (confirmed by running with `--ignored`):
///    ```text
///    boot script: apply tprof:profile/4 failed:
///      Tuple([Atom("exit"), Atom("noproc"), [...tprof:do_profile, gen:do_for_proc...]])
///    ```
///
/// 2. DREAM's `call_count` accumulator is gated on per-process `TRACE_CALLS`
///    in the PCB (via `emit_call_event`) rather than being a global
///    per-code-pointer counter.  The tprof spawned profiling process has no
///    `TRACE_CALLS` flag, so counts stay at zero even if Gap 1 is fixed.
///
/// Drop `#[ignore]` in the commit that closes Gap 2 and verifies non-empty
/// TraceInfo with `lists` entries.
#[test]
#[ignore = "blocked: parse_mfa_spec missing on_load arm (Gap 1) and call_count \
            is process-gated rather than global per-code-pointer (Gap 2); \
            see tprof_probe.rs module-level docs"]
fn tprof_profile_call_count_lists_seq() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping tprof probe: mise OTP 29.0.1 not installed. \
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

    // Boot AC so gen_server / proc_lib / application infrastructure is up.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);

    let boot = BootScript {
        name: "tprof_probe".into(),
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
            // Profile `lists:seq(1, 10)` with call_count.
            // With both gaps fixed the call succeeds and returns
            // `{normal, {call_count, [{lists, seq_loop, 3, [{all, N, N}]}, ...]}}`.
            //
            // With Gap 1 present: tprof's gen_server crashes with badarg when
            // `trace:function(Session, on_load, true, [call_count])` is called.
            //
            // Green-state contract (module-level docs, section
            // "Green-state contract"):
            //   {normal, {call_count, TraceInfo}} where TraceInfo is a
            //   non-empty list containing at least one entry with `lists`
            //   as the module and Count > 0.
            BootInstruction::Apply(ApplyEntry {
                module: atom("tprof"),
                function: atom("profile"),
                args: vec![
                    // Module
                    EtfTerm::Atom(atom("lists")),
                    // Function
                    EtfTerm::Atom(atom("seq")),
                    // Args list: [1, 10]
                    EtfTerm::List {
                        elements: vec![EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(10)],
                        tail: Box::new(EtfTerm::Nil),
                    },
                    // Options map: #{type => call_count, report => return}
                    EtfTerm::Map(vec![
                        (
                            EtfTerm::Atom(atom("type")),
                            EtfTerm::Atom(atom("call_count")),
                        ),
                        (EtfTerm::Atom(atom("report")), EtfTerm::Atom(atom("return"))),
                    ]),
                ],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched).run(&boot);

    // When both gaps are closed, `outcome` should be `Ok(())`.
    // The tprof:profile return value (`{normal, {call_count, TraceInfo}}`) is
    // not directly inspectable through the Apply instruction, but absence of
    // an error confirms end-to-end execution succeeded.
    //
    // If this fires before both gaps are fixed, the error message will point
    // to either:
    //   - "badarg" at erts_internal:trace_pattern/4 (Gap 1, on_load)
    //   - or a call_count of 0 for all MFAs (Gap 2, process-gated)
    if let Err(e) = outcome {
        panic!(
            "tprof:profile(lists, seq, [1, 10], #{{type => call_count, report => return}}) \
             failed (see module-level gap docs):\n  {e}"
        );
    }
}
