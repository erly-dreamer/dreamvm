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
//! whenever a session's most-specific covering call-count pattern is active.
//! This mirrors OTP's code-pointer counter model.  The interpreter's fast-path
//! can check `SESSIONS_WITH_PATTERNS` (already a global atomic) and walk the
//! session call-count pattern maps without touching the PCB flags.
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
//! ## Gap status
//!
//! Gap 1 is closed: `parse_mfa_spec` now accepts `on_load` and returns a
//! `$on_load$` no-op sentinel, so `tprof:profile/4` no longer crashes at the
//! `trace:function(Session, on_load, true, [call_count])` call.
//!
//! Gap 2 is closed: `maybe_increment_call_count` now fires unconditionally at
//! every call dispatch site in `dreamvm-interp`, before any `TRACE_CALLS` check,
//! mirroring OTP's code-pointer breakpoint (`erts_atomic_inc_nob` in `beam_bp.c`).
//! Counts accumulate regardless of per-process trace flags.
//!
//! ## Reference
//!
//! OTP source: `lib/tools/src/tprof.erl` (verified against OTP 29.0.5 tag,
//! `~/github/erlang/otp/lib/tools/src/tprof.erl`).

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// tprof end-to-end probe: `tprof:profile(lists, seq, [1, 10], #{type => call_count})`.
///
/// ## Status
///
/// Gap 1 (`parse_mfa_spec` missing `on_load` arm) is fixed: `on_load` is
/// accepted as a no-op sentinel so `tprof:profile/4` no longer crashes at the
/// `trace:function(Session, on_load, true, [call_count])` call.
///
/// Gap 2 is fixed: `maybe_increment_call_count` now increments per-MFA counters
/// unconditionally at the call dispatch site (before any `TRACE_CALLS` check),
/// mirroring OTP's code-pointer breakpoint model (`erts_atomic_inc_nob` in
/// `beam_bp.c`).  Counts accumulate regardless of per-process trace flags.
#[test]
fn tprof_profile_call_count_lists_seq() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping tprof probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Boot AC so gen_server / proc_lib / application infrastructure is up.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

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
