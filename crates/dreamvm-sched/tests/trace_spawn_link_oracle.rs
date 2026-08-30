//! Differential trace oracle for the parent-side `spawn` + `link` procs events
//! on a LINKED spawn, in both the MFA form (`spawn_link/3`) and the fun form
//! (`spawn_link/1`).
//!
//! ## What this pins
//!
//! When a process traced with `[procs]` performs a linked spawn, OTP delivers
//! TWO parent-side events, in order: `spawn` then `link`. DREAM historically
//! emitted only the `spawn`. This oracle pins the full pair against OTP 29.0.5
//! for both spawn shapes, plus the fun-form spawn MFA fidelity.
//!
//! ## Ground truth (probed against OTP 29.0.5, [procs] on the parent)
//!
//! The `trace_spawn_link_events:run/0` parent does an MFA `spawn_link/3` (child
//! A) then a fun `spawn_link/1` (child B):
//!
//!   {trace, Parent, spawn, ChildA, {trace_spawn_link_events, worker, []}}
//!   {trace, Parent, link,  ChildA}
//!   {trace, Parent, spawn, ChildB, {erlang, apply, [Fun, []]}}
//!   {trace, Parent, link,  ChildB}
//!   {trace, Parent, getting_unlinked, ChildA}   % children exit -> link teardown
//!   {trace, Parent, getting_unlinked, ChildB}
//!   {trace, Parent, exit,  normal}
//!
//! The fun-form spawn MFA is `{erlang, apply, [Fun, []]}` carrying the ORIGINAL
//! fun term -- NOT the closure's lowered `{Mod, '-fun-name-', []}`.
//!
//! ## Why this is a real-`.beam` oracle, not a mock
//!
//! The tracee is the committed `trace_spawn_link_events.beam` fixture, compiled
//! from `crates/dreamvm-test-fixtures/sources/trace_spawn_link_events.erl`
//! against the `mise.toml`-pinned OTP 29.0.5. The real `spawn_link/{1,3}` BIFs
//! fire the real trace-emit path; we assert on the actual trace tuples delivered
//! to a tracer process's mailbox.
//!
//! OTP source:
//!   - erts/emulator/beam/erl_process.c:12885 (trace_proc_spawn am_spawn)
//!   - erts/emulator/beam/erl_process.c:12887 (trace_proc am_link, SPO_LINK)
//!   - erts/preloaded/src/erlang.erl spawn_link/1 (erlang:apply/[F,[]] lowering)

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};
use dreamvm_trace::flags as trace_flags;

fn build_sched(fixture: &str) -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("trace fixture activates");
    (sched, module)
}

/// A process that parks forever, accumulating its mailbox -- used as the tracer.
fn spawn_parked_tracer(sched: &mut Scheduler) -> dreamvm_term::Pid {
    use dreamvm_ir::{
        FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
    };

    let at = sched.atom_table();
    let module_atom: erly_symbols::Atom = "spawn_link_tracer".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = at.intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let m = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let m = sched
        .activate_portable_module(Arc::new(m))
        .expect("tracer fixture activates");
    sched.spawn_activated_module(
        m,
        EntryPoint {
            function: func_name,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

/// Run `trace_spawn_link_events:run/0` with `[procs]` + a dedicated tracer on
/// the parent, drive to quiescence, return the ordered tracer mailbox.
fn run_spawn_link_scenario() -> Vec<Term> {
    let (mut sched, module) = build_sched("trace_spawn_link_events");

    let tracer_pid = spawn_parked_tracer(&mut sched);

    let run_fn = sched.atom_table().intern("run").expect("intern");
    let root_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    sched
        .test_with_resident_mut_preserving_membership(&root_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_PROCS;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("root exists");

    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Drained => break,
            RunResult::Exception(pid, err) if pid == root_pid => {
                panic!("root raised: {err:?}");
            }
            _ => {}
        }
    }

    sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("tracer exists")
}

/// Render a term into a compact canonical string for assertion. Concrete pids
/// collapse to `$pid` and funs to `$fun` so the assertion keys on structure,
/// not on nondeterministic identity.
fn render_term(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Pid(_) => "$pid".to_string(),
        ReprView::Ref(_) => "$ref".to_string(),
        ReprView::Fun(_) => "$fun".to_string(),
        ReprView::Nil => "[]".to_string(),
        ReprView::Tuple(elems) => {
            let inner: Vec<String> = elems.iter().map(render_term).collect();
            format!("{{{}}}", inner.join(","))
        }
        _ => {
            let mut items = Vec::new();
            let mut cur = t.clone();
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(head, tail) => {
                        items.push(render_term(head));
                        cur = tail.clone();
                    }
                    _ => {
                        items.push(render_term(&cur));
                        break;
                    }
                }
            }
            format!("[{}]", items.join(","))
        }
    }
}

/// Extract the ordered `(what, rendered_payload)` for the parent-side procs
/// events we care about: `spawn` (a 5-tuple `{trace, P, spawn, Child, MFA}`)
/// and `link` (a 4-tuple `{trace, P, link, Child}`).
///
/// For `spawn` the payload is the MFA (element 4); for `link` it is the child
/// pid (element 3). All from the SAME parent pid (the traced root).
fn parent_spawn_link_seq(msgs: &[Term]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for t in msgs {
        let ReprView::Tuple(e) = t.view() else {
            continue;
        };
        let what = match e.get(2).map(|x| x.view()) {
            Some(ReprView::Atom(a)) => a.atom().as_str().to_string(),
            _ => continue,
        };
        match what.as_str() {
            "spawn" if e.len() == 5 => out.push(("spawn".to_string(), render_term(&e[4]))),
            "link" if e.len() == 4 => out.push(("link".to_string(), render_term(&e[3]))),
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// A linked spawn emits BOTH a parent `spawn` AND a paired parent `link`, in
// that order, for both the MFA and the fun spawn forms. The fun-form spawn MFA
// is `{erlang, apply, [Fun, []]}`.
// ---------------------------------------------------------------------------

#[test]
fn spawn_link_emits_parent_spawn_then_link_pair_both_forms() {
    let msgs = run_spawn_link_scenario();
    let seq = parent_spawn_link_seq(&msgs);

    assert_eq!(
        seq,
        vec![
            // MFA spawn_link/3: spawn then link, MFA carries the real {M,F,A}.
            (
                "spawn".to_string(),
                "{trace_spawn_link_events,worker,[]}".to_string()
            ),
            ("link".to_string(), "$pid".to_string()),
            // fun spawn_link/1: spawn then link, MFA = {erlang, apply, [Fun, []]}.
            ("spawn".to_string(), "{erlang,apply,[$fun,[]]}".to_string()),
            ("link".to_string(), "$pid".to_string()),
        ],
        "linked spawn must emit a parent spawn+link pair (in order) for both \
         the MFA and fun forms, with the fun-form MFA = {{erlang,apply,[Fun,[]]}}: {seq:?}"
    );
}
