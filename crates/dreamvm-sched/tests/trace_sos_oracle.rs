//! Differential trace oracle for `set_on_spawn` / `set_on_first_spawn` and
//! `set_on_link` / `set_on_first_link` trace-flag INHERITANCE (observability).
//!
//! The design's section-1 flag rows listed `set_on_spawn` / `set_on_first_spawn`
//! / `set_on_link` / `set_on_first_link` as "parsed; inheritance partial." This
//! oracle pins the completed inheritance against OTP 29.0.5:
//!
//!   * `set_on_spawn` (SOS): a parent traced with SOS propagates its trace
//!     flags + tracer to EVERY child it spawns.
//!   * `set_on_first_spawn` (SOS1): same, but only the FIRST child inherits --
//!     SOS1|SOS clear on the parent after the first spawn.
//!   * `set_on_link` (SOL): a process traced with SOL propagates flags + tracer
//!     to a process it `link/1`s.
//!   * `set_on_first_link` (SOL1): same, but only the FIRST linked process
//!     inherits -- SOL1|SOL clear on the linker after the first link.
//!
//! ## Why this is a real-`.beam` oracle, not a mock
//!
//! The tracees are the committed `trace_sos_events.beam` / `trace_sol_events.beam`
//! fixtures, compiled from `crates/dreamvm-test-fixtures/sources/*.erl` against
//! the `mise.toml`-pinned OTP 29.0.5 (`cargo xtask gen-fixtures` +
//! `check-fixture-provenance`). The real `spawn` / `link` BIFs fire the real
//! inheritance path; each inheriting child/target then runs the real
//! `register` / `unregister` BIFs, firing the real procs hooks; and we assert on
//! the actual trace tuples delivered to a tracer process's mailbox.
//!
//! ## Ground truth (probed against OTP 29.0.5, `escript` trace probe)
//!
//! The parent/linker is traced with `[procs, <Flag>]` + a dedicated tracer.
//! Each inheriting child/target emits a `register` / `unregister` pair ON
//! ITSELF (plus its own `exit`), which only appears if it inherited the parent's
//! `procs` flag + tracer:
//!
//!   SOS  -> child A {register,unregister} AND child B {register,unregister}
//!   SOS1 -> child A {register,unregister} ONLY (child B emits nothing)
//!   SOL  -> target A {register,unregister} AND target B {register,unregister}
//!   SOL1 -> target A {register,unregister} ONLY (target B emits nothing)
//!
//! Pids are pinned structurally; the oracle keys on the COUNT of distinct
//! tracees that emitted `register` (1 for the `*_first_*` variants, 2 otherwise)
//! and on the name atom carried by each `register` event.
//!
//! OTP source:
//!   - erts/emulator/beam/erl_process.c:12684 (erl_create_process: SOS/SOS1
//!     inheritance + self-clearing on both child and parent)
//!   - erts/emulator/beam/erl_proc_sig_queue.c:602 (sig_enqueue_trace: SOL/SOL1
//!     inheritance + self-clearing on both linker and target)
//!   - erts/emulator/beam/register.c (register/unregister proc events)

use std::collections::BTreeSet;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Pid, ReprView, Term};
use dreamvm_trace::flags as trace_flags;

/// Build a scheduler with the named inheritance fixture loaded.
fn build_sched(fixture: &str) -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("trace inheritance fixture activates");
    (sched, module)
}

/// Spawn a process that parks forever, accumulating its mailbox -- used as the
/// tracer so we can read back the trace messages it received.
fn spawn_parked_tracer(sched: &mut Scheduler) -> Pid {
    use dreamvm_ir::{
        FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
    };

    let at = sched.atom_table();
    let module_atom: erly_symbols::Atom = "sos_tracer".parse().expect("module atom");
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

/// Run `<fixture>:run(ignore)` with `[procs | extra_flag]` + a dedicated tracer
/// installed on the PARENT/LINKER before its first slot. Returns the ordered
/// trace messages delivered to the tracer.
fn run_scenario(fixture: &str, extra_flag: u32) -> Vec<Term> {
    let (mut sched, module) = build_sched(fixture);

    let tracer_pid = spawn_parked_tracer(&mut sched);

    let run_fn = sched.atom_table().intern("run").expect("intern");
    let ignore = Term::atom_indexed(sched.atom_table().intern("ignore").expect("intern"));
    let root_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![ignore],
        },
        SpawnOpts::default(),
    );

    // Install [procs | extra_flag] + tracer on the parent/linker before it runs.
    let flags = trace_flags::TRACE_PROCS | extra_flag;
    sched
        .test_with_resident_mut_preserving_membership(&root_pid, |proc| {
            proc.flags.trace_flags |= flags;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("root exists");
    // NOTE: procs events (spawn / register / unregister / exit) gate purely on
    // the PCB `trace_flags` + tracer (`process_trace_pair`), NOT on the global
    // session `tracees` map -- so this oracle does NOT touch `vm.trace`. That
    // keeps the four scenarios independent of the process-global session
    // registry, which would otherwise race when the tests run in parallel.

    // Drive to quiescence (all spawned children/targets drain).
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

/// Extract `(tracee_pid, name_atom)` for every `register` event in the tracer
/// mailbox. A `register` event fired by a child/target proves it inherited the
/// parent's `procs` flag + tracer. The tracee pid is element 1, the name is
/// element 3 (the `{trace, Pid, register, Name}` shape; `trace_ts` not used
/// here since no timestamp flag is set).
fn register_events(msgs: &[Term]) -> Vec<((u32, u32), String)> {
    let mut out = Vec::new();
    for t in msgs {
        let ReprView::Tuple(e) = t.view() else {
            continue;
        };
        if e.len() != 4 {
            continue;
        }
        let is_register =
            matches!(e[2].view(), ReprView::Atom(a) if a.atom().as_str() == "register");
        if !is_register {
            continue;
        }
        let ReprView::Pid(p) = e[1].view() else {
            continue;
        };
        let ReprView::Atom(name) = e[3].view() else {
            continue;
        };
        out.push(((p.id(), p.serial()), name.atom().as_str().to_string()));
    }
    out
}

/// SORTED set of names registered by inheriting tracees. The oracle keys on the
/// SET, not the order: DREAM's scheduler interleaves the independent child /
/// target processes nondeterministically, and OTP likewise makes no inter-
/// process trace-event ordering guarantee. What is invariant is WHICH tracees
/// inherited (and thus emitted a `register`), not the order they were scheduled.
fn registered_names(msgs: &[Term]) -> Vec<String> {
    let mut names: Vec<String> = register_events(msgs).into_iter().map(|(_, n)| n).collect();
    names.sort();
    names.dedup();
    names
}

/// Count of DISTINCT tracees that emitted a `register` event (i.e. inherited).
fn inheriting_tracee_count(msgs: &[Term]) -> usize {
    register_events(msgs)
        .into_iter()
        .map(|(pid, _)| pid)
        .collect::<BTreeSet<(u32, u32)>>()
        .len()
}

/// Extract `(child_pid, mfa_render)` for every `spawned` event in the tracer
/// mailbox.
///
/// A child traced via `set_on_spawn` inheritance emits a
/// `{trace, Child, spawned, ParentPid, {M, F, Args}}` event ON ITSELF -- the
/// child-side counterpart to the parent's `spawn` event. The tracee (child) pid
/// is element 1, the spawn MFA is element 4.
///
/// OTP source: `erts/emulator/beam/erl_process.c:12899`
/// (`trace_proc_spawn(p, am_spawned, parent_id, mod, func, args)`).
fn spawned_events(msgs: &[Term]) -> Vec<((u32, u32), String)> {
    let mut out = Vec::new();
    for t in msgs {
        let ReprView::Tuple(e) = t.view() else {
            continue;
        };
        if e.len() != 5 {
            continue;
        }
        let is_spawned = matches!(e[2].view(), ReprView::Atom(a) if a.atom().as_str() == "spawned");
        if !is_spawned {
            continue;
        }
        let ReprView::Pid(p) = e[1].view() else {
            continue;
        };
        out.push(((p.id(), p.serial()), render_term(&e[4])));
    }
    out
}

/// Render a term into a compact canonical string for assertion (atoms bare,
/// ints decimal, pids `$pid`, tuples `{..}`, lists `[..]`).
fn render_term(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Pid(_) => "$pid".to_string(),
        ReprView::Ref(_) => "$ref".to_string(),
        ReprView::Nil => "[]".to_string(),
        ReprView::Tuple(elems) => {
            let inner: Vec<String> = elems.iter().map(render_term).collect();
            format!("{{{}}}", inner.join(","))
        }
        _ => {
            // Cons / list: walk the proper-list spine.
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

// ---------------------------------------------------------------------------
// set_on_spawn: the inheriting child emits its own `spawned` event.
//
// OTP delivers BOTH a parent `spawn` event AND a child `spawned` event when a
// child inherits tracing via set_on_spawn. The child-side `spawned` event was
// missing in DREAM (only the parent `spawn` was emitted). Probed against OTP
// 29.0.5:
//   {trace, Child, spawned, ParentPid, {trace_sos_events, child, [Name]}}
// ---------------------------------------------------------------------------

#[test]
fn set_on_spawn_emits_spawned_event_on_each_child() {
    let msgs = run_scenario("trace_sos_events", trace_flags::TRACE_SOS);
    let mut spawned: Vec<String> = spawned_events(&msgs).into_iter().map(|(_, m)| m).collect();
    spawned.sort();
    assert_eq!(
        spawned,
        vec![
            "{trace_sos_events,child,[sos_child_a]}".to_string(),
            "{trace_sos_events,child,[sos_child_b]}".to_string(),
        ],
        "each inheriting child must emit a `spawned` event carrying its spawn MFA: {spawned:?}"
    );
    // The `spawned` tracee is the CHILD itself, and there must be two distinct
    // children -- exactly mirroring the `register` inheritance count.
    let distinct: BTreeSet<(u32, u32)> =
        spawned_events(&msgs).into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        distinct.len(),
        2,
        "set_on_spawn: two distinct children must each emit a spawned event"
    );
}

// ---------------------------------------------------------------------------
// set_on_spawn: BOTH children inherit.
// ---------------------------------------------------------------------------

#[test]
fn set_on_spawn_propagates_to_every_child() {
    let msgs = run_scenario("trace_sos_events", trace_flags::TRACE_SOS);
    let names = registered_names(&msgs);
    assert_eq!(
        names,
        vec!["sos_child_a".to_string(), "sos_child_b".to_string()],
        "both children must inherit procs under set_on_spawn: {names:?}"
    );
    assert_eq!(
        inheriting_tracee_count(&msgs),
        2,
        "set_on_spawn: two distinct children must inherit"
    );
}

// ---------------------------------------------------------------------------
// set_on_first_spawn: ONLY the first child inherits.
// ---------------------------------------------------------------------------

#[test]
fn set_on_first_spawn_propagates_to_first_child_only() {
    let msgs = run_scenario("trace_sos_events", trace_flags::TRACE_SOS1);
    let names = registered_names(&msgs);
    assert_eq!(
        names,
        vec!["sos_child_a".to_string()],
        "only the FIRST child inherits under set_on_first_spawn: {names:?}"
    );
    assert_eq!(
        inheriting_tracee_count(&msgs),
        1,
        "set_on_first_spawn: exactly one child inherits"
    );
}

// ---------------------------------------------------------------------------
// set_on_link: BOTH linked targets inherit.
// ---------------------------------------------------------------------------

#[test]
fn set_on_link_propagates_to_every_linked_target() {
    let msgs = run_scenario("trace_sol_events", trace_flags::TRACE_SOL);
    let names = registered_names(&msgs);
    assert_eq!(
        names,
        vec!["sol_target_a".to_string(), "sol_target_b".to_string()],
        "both targets must inherit procs at link under set_on_link: {names:?}"
    );
    assert_eq!(
        inheriting_tracee_count(&msgs),
        2,
        "set_on_link: two distinct targets must inherit"
    );
}

// ---------------------------------------------------------------------------
// set_on_first_link: ONLY the first linked target inherits.
// ---------------------------------------------------------------------------

#[test]
fn set_on_first_link_propagates_to_first_target_only() {
    let msgs = run_scenario("trace_sol_events", trace_flags::TRACE_SOL1);
    let names = registered_names(&msgs);
    assert_eq!(
        names,
        vec!["sol_target_a".to_string()],
        "only the FIRST linked target inherits under set_on_first_link: {names:?}"
    );
    assert_eq!(
        inheriting_tracee_count(&msgs),
        1,
        "set_on_first_link: exactly one target inherits"
    );
}
