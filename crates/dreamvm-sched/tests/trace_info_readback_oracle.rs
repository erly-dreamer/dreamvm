//! Differential oracle for `erlang:trace/3` flag-list validation +
//! `erlang:trace_info/2` MFA read-back, driven end-to-end through the real
//! BIFs from BEAM bytecode (trace match-spec sweep, ADR 0008).
//!
//! The `trace_info_readback.beam` fixture (compiled from
//! `crates/dreamvm-test-fixtures/sources/trace_info_readback.erl` against the
//! `mise.toml`-pinned OTP 29.0.1) plays the role a profiler / `:dbg` front end
//! plays: it calls `erlang:trace/3` with malformed flag lists (expecting
//! `badarg`), installs `global` / `local` / match-spec patterns on its own
//! `target/1`, reads the patterns back with `erlang:trace_info/2`, and returns
//! a structured result. This oracle runs the SAME fixture through DREAM's real
//! interpreter + BIF dispatch and asserts the result canonicalises to the
//! IDENTICAL form OTP 29.0.1 produces.
//!
//! ## Why this is a real-`.beam` oracle, not a mock
//!
//! Every `erlang:trace/3` / `erlang:trace_pattern/3` / `erlang:trace_info/2`
//! call runs as actual interpreter dispatch into the BIF surface. A test that
//! poked `trace_info_body` directly would be asserting on the function, not on
//! the VM as a BEAM-compatible whole. This drives the public surface.
//!
//! ## OTP 29.0.1 ground truth (captured verbatim by escript on the fixture)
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
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Load `trace_info_readback.beam`, run `run/0`, return its value term.
fn run_fixture() -> Term {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_info_readback");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if pid == entry => {
                return value;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace_info_readback:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("trace_info_readback:run/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
    panic!("trace_info_readback:run/0 never returned");
}

/// Render a term into a canonical ASCII string: atoms bare, integers decimal,
/// tuples `{..}`, lists `[..]`, no spaces. The fixture's result carries no
/// pids/refs (it traces an MFA, not a process), so the rendering is fully
/// value-stable -- byte-identical to the OTP capture.
fn render(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Nil => "[]".to_string(),
        ReprView::Tuple(elems) => {
            let inner = elems.iter().map(render).collect::<Vec<_>>().join(",");
            format!("{{{inner}}}")
        }
        ReprView::Cons(_, _) => {
            let inner = list_elems(t)
                .iter()
                .map(render)
                .collect::<Vec<_>>()
                .join(",");
            format!("[{inner}]")
        }
        other => panic!("unsupported term in trace_info result: {other:?}"),
    }
}

fn list_elems(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                out.push(h.clone());
                cur = tl.clone();
            }
            other => panic!("improper list in trace_info result: {other:?}"),
        }
    }
    out
}

/// The whole `run/0` result canonicalises to OTP 29.0.1's exact output.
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
        "DREAM's trace/3 validation + trace_info/2 read-back diverges from OTP 29.0.1"
    );
}
