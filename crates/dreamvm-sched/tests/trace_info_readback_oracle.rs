#![cfg(feature = "beam")]

//! Differential oracle for `erlang:trace/3` flag-list validation +
//! `erlang:trace_info/2` MFA read-back, driven end-to-end through the real
//! BIFs from BEAM bytecode (trace match-spec sweep, ADR 0008).
//!
//! The `trace_info_readback.beam` fixture (compiled from
//! `crates/dreamvm-test-fixtures/sources/trace_info_readback.erl` against the
//! `mise.toml`-pinned OTP 29.0.5) plays the role a profiler / `:dbg` front end
//! plays: it calls `erlang:trace/3` with malformed flag lists (expecting
//! `badarg`), installs `global` / `local` / match-spec patterns on its own
//! `target/1`, reads the patterns back with `erlang:trace_info/2`, and returns
//! a structured result. This oracle runs the SAME fixture through DREAM's real
//! interpreter + BIF dispatch and asserts the result canonicalises to the
//! IDENTICAL form OTP 29.0.5 produces.
//!
//! ## Why this is a real-`.beam` oracle, not a mock
//!
//! Every `erlang:trace/3` / `erlang:trace_pattern/3` / `erlang:trace_info/2`
//! call runs as actual interpreter dispatch into the BIF surface. A test that
//! poked `trace_info_body` directly would be asserting on the function, not on
//! the VM as a BEAM-compatible whole. This drives the public surface.
//!
//! ## OTP 29.0.5 ground truth (captured verbatim by escript on the fixture)
//!
//! ```text
//! {[caught_badarg,caught_badarg,caught_badarg,caught_badarg,caught_badarg,
//!   caught_badarg],
//!  {{traced,global},{match_spec,[]}},
//!  {{traced,local},{match_spec,[]}},
//!  {{traced,local},
//!   {match_spec,[{'_',[],[{message,hello}]}]},
//!   {all,[{traced,local},
//!         {match_spec,[{'_',[],[{message,hello}]}]},
//!         {meta,false},
//!         {meta_match_spec,false},
//!         {call_memory,false},
//!         {call_time,false},
//!         {call_count,false}]}},
//!  {{traced,false},{match_spec,false},{all,false}}}
//! ```
//!
//! The six `caught_badarg` confirm OTP rejects (and DREAM must reject):
//! `[bogus_flag]`, `[gc]`, `[scheduler]`, `[call, bogus_flag]`, `[{frob, 1}]`,
//! and `[42]`.
//!
//! OTP source: `erts/emulator/beam/erl_bif_trace.c`
//! (`erts_trace_flags` validation, `trace_info_func` read-back).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term as EtfTerm;

/// Load `trace_info_readback.beam`, run `run/0`, return its value term.
fn run_fixture() -> EtfTerm {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_info_readback");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    // Public trace/3 delegates through the pinned internal wrapper. Load its
    // real dependency so validation reaches the native boundary.
    for name in ["otp/erlang", "otp/lists"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse actual trace readback dependency");
        let dependency = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower actual trace readback dependency");
        sched
            .activate_portable_module(Arc::new(dependency))
            .expect("activate exact trace readback dependency");
    }
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable trace info result");
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace_info_readback:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(error) = err {
                    panic!(
                        "trace_info_readback raised: reason={:?} stack={:?}",
                        dreamvm_etf::owned_to_etf(error.reason().clone()),
                        dreamvm_etf::owned_to_etf(error.stacktrace().clone())
                    );
                }
                panic!("trace_info_readback:run/0 raised: {err:?}");
            }
            RunResult::Drained => sched.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("trace_info_readback:run/0 never returned");
}

/// Render a term into a canonical ASCII string: atoms bare, integers decimal,
/// tuples `{..}`, lists `[..]`, no spaces. The fixture's result carries no
/// pids/refs (it traces an MFA, not a process), so the rendering is fully
/// value-stable -- byte-identical to the OTP capture.
fn render(t: &EtfTerm) -> String {
    match t {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        EtfTerm::Integer(n) => n.to_string(),
        EtfTerm::SmallInteger(n) => n.to_string(),
        EtfTerm::Nil => "[]".to_owned(),
        EtfTerm::Tuple(elements) => {
            let inner = elements.iter().map(render).collect::<Vec<_>>().join(",");
            format!("{{{inner}}}")
        }
        EtfTerm::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), EtfTerm::Nil),
                "proper trace info list"
            );
            let inner = elements.iter().map(render).collect::<Vec<_>>().join(",");
            format!("[{inner}]")
        }
        other => panic!("unsupported term in trace_info result: {other:?}"),
    }
}

/// The whole `run/0` result canonicalises to OTP 29.0.5's exact output.
#[test]
fn trace_info_readback_matches_otp_29() {
    // The OTP capture above, rendered in the same spaceless canonical form.
    const OTP: &str = concat!(
        "{",
        "[caught_badarg,caught_badarg,caught_badarg,caught_badarg,caught_badarg,caught_badarg],",
        "{{traced,global},{match_spec,[]}},",
        "{{traced,local},{match_spec,[]}},",
        "{{traced,local},",
        "{match_spec,[{_,[],[{message,hello}]}]},",
        "{all,[{traced,local},",
        "{match_spec,[{_,[],[{message,hello}]}]},",
        "{meta,false},",
        "{meta_match_spec,false},",
        "{call_memory,false},",
        "{call_time,false},",
        "{call_count,false}]}},",
        "{{traced,false},{match_spec,false},{all,false}}",
        "}"
    );

    let got = render(&run_fixture());
    assert_eq!(
        got, OTP,
        "DREAM's trace/3 validation + trace_info/2 read-back diverges from OTP 29.0.5"
    );
}
