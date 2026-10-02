//! The systematized ADR-0008 trace differential (observability O7).
//!
//! This is the DREAM half of the O7 trace oracle. The OTP half --
//! `cargo xtask gen-trace-oracle` -- captures the exact tracer-message sequence
//! each scenario produces under the `mise.toml`-pinned OTP 29.0.5, normalizes
//! it, and writes the committed oracle
//! (`crates/dreamvm-sched/tests/oracles/trace_oracle.toml`). This test replays
//! the SAME scenarios through DREAM, normalizes DREAM's tracer mailbox into the
//! IDENTICAL canonical form, and asserts equality scenario-by-scenario.
//!
//! ## Why this is a real-`.beam` oracle, not a mock
//!
//! Every scenario's tracee is a committed `.beam` fixture (trace_matchspec,
//! trace_o2_events, dbg_trace_smoke, trace_self_gc) compiled from
//! `crates/dreamvm-test-fixtures/sources/` against the pinned OTP. The
//! interpreter runs the real bytecode; the real trace dispatch fires; we assert
//! on the actual trace tuples delivered to a tracer process's mailbox. A test
//! asserting on the trace engine's internal result would be testing the engine,
//! not the VM -- the anti-pattern this oracle avoids (ADR 0008).
//!
//! ## Why this consolidates the per-chunk oracles
//!
//! Before O7, each trace chunk shipped its own ad-hoc oracle test with
//! hand-asserted, OTP-probed expectations (trace_matchspec_oracle.rs,
//! trace_o2_oracle.rs, dbg_trace_smoke_oracle.rs). Those remain (they assert
//! finer-grained invariants -- monotonic timestamp ordering, scheduler-event
//! presence -- that a flat sequence equality does not). O7 ADDS the generated
//! backbone: one committed oracle, captured from OTP by a single regenerate-
//! audited command, that the differential checks message-for-message. A new
//! trace event shape adds a scenario to the escript + a `[[scenarios]]` block;
//! the discipline scales without a new bespoke test per chunk.
//!
//! ## Canonical normalized form (design section 7)
//!
//! Pids/refs and wall-clock timestamps legitimately differ between OTP and
//! DREAM; the oracle pins the SHAPE, not those values. The renderer below
//! emits the byte-identical canonical string the xtask escript emits:
//!   - pids   -> `$pid`,  refs -> `$ref`
//!   - the `{trace_ts,...}` timestamp element -> `$ts_now` (`{MS,S,US}`),
//!     `$ts_mono` (bare int), or `$ts_strict` (`{Time,Unique}`)
//!   - atoms bare, integers decimal, tuples `{..}` / lists `[..]`, no spaces.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, PortableModuleAtomImage, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};
use dreamvm_trace::flags as trace_flags;
use dreamvm_trace::registry::{MatchSpecValue, MfaKey};

// ---------------------------------------------------------------------------
// Committed-oracle loading
// ---------------------------------------------------------------------------

/// One scenario's committed expectation: name + ordered canonical event lines.
#[derive(Debug)]
struct OracleScenario {
    name: String,
    events: Vec<String>,
}

/// Load every `[[scenarios]]` block from the committed trace oracle.
fn load_oracle() -> Vec<OracleScenario> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/trace_oracle.toml"
    );
    let text = std::fs::read_to_string(path).expect("read trace_oracle.toml");
    let value: toml::Value = toml::from_str(&text).expect("parse trace_oracle.toml");
    let scenarios = value
        .get("scenarios")
        .and_then(|s| s.as_array())
        .expect("[[scenarios]] array");
    scenarios
        .iter()
        .map(|s| OracleScenario {
            name: s
                .get("name")
                .and_then(|n| n.as_str())
                .expect("scenario name")
                .to_string(),
            events: s
                .get("events")
                .and_then(|e| e.as_array())
                .expect("events array")
                .iter()
                .map(|e| e.as_str().expect("event string").to_string())
                .collect(),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Canonical renderer -- byte-identical to the xtask escript's `render/1`
// ---------------------------------------------------------------------------

/// Render a normalized trace term into the canonical string the oracle stores.
///
/// `trace_ts` 5-tuples have their final (timestamp) element replaced by a shape
/// placeholder; pids and refs become `$pid` / `$ref`.
fn render(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Pid(_) => "$pid".to_string(),
        ReprView::Ref(_) => "$ref".to_string(),
        ReprView::Nil => "[]".to_string(),
        ReprView::Tuple(elems) => {
            // Detect the `{trace_ts, P, Tag, Data, TS}` 5-tuple and normalize
            // its timestamp element by shape (mirrors the escript's
            // `normalize({trace_ts,...})` + `ts_shape/1`).
            if is_trace_ts(elems) {
                let inner = [
                    render(&elems[0]),
                    render(&elems[1]),
                    render(&elems[2]),
                    render(&elems[3]),
                    ts_shape(&elems[4]),
                ]
                .join(",");
                format!("{{{inner}}}")
            } else {
                let inner = elems.iter().map(render).collect::<Vec<_>>().join(",");
                format!("{{{inner}}}")
            }
        }
        ReprView::Cons(_, _) => {
            let inner = list_elems(t)
                .iter()
                .map(render)
                .collect::<Vec<_>>()
                .join(",");
            format!("[{inner}]")
        }
        other => panic!("trace oracle renderer: unsupported term in trace message: {other:?}"),
    }
}

/// True when `elems` is a `{trace_ts, _, _, _, _}` 5-tuple.
fn is_trace_ts(elems: &[Term]) -> bool {
    elems.len() == 5
        && matches!(
            elems[0].view(),
            ReprView::Atom(a) if a.atom().as_str() == "trace_ts"
        )
}

/// Map a timestamp element to its shape placeholder, mirroring the escript's
/// `ts_shape/1`: `{MS,S,US}` -> `$ts_now`, `{Time,Unique}` -> `$ts_strict`,
/// bare integer -> `$ts_mono`.
fn ts_shape(t: &Term) -> String {
    match t.view() {
        ReprView::Tuple(e) if e.len() == 3 => "$ts_now".to_string(),
        ReprView::Tuple(e) if e.len() == 2 => "$ts_strict".to_string(),
        ReprView::Int(_) => "$ts_mono".to_string(),
        other => panic!("trace oracle: unexpected timestamp shape: {other:?}"),
    }
}

/// Collect a proper list's elements into a `Vec`.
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
            other => panic!("trace oracle: improper list in trace message: {other:?}"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Shared replay harness
// ---------------------------------------------------------------------------

/// Build a scheduler with the named fixture loaded.
fn build_sched(fixture: &str) -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    let owner = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, owner)
}

/// Spawn a process that parks immediately (waits forever) so its mailbox
/// accumulates messages without being consumed -- used for the tracer and for
/// the `Other` link target in the procs scenarios.
fn spawn_parked(sched: &mut Scheduler) -> DreamPid {
    use dreamvm_ir::{FunctionIr, Instruction, Label, LabelOffsets, Register};

    let mod_name = "parked_proc"
        .parse::<erly_symbols::Atom>()
        .expect("fixed parked module atom");
    let func_name = "run"
        .parse::<erly_symbols::Atom>()
        .expect("fixed parked function atom");
    let atom_image = PortableModuleAtomImage::new(vec![mod_name.clone(), func_name.clone()])
        .expect("parked module atom image is unique");
    let module_locus = atom_image
        .locus_of(&mod_name)
        .expect("parked module name belongs to its image");
    let function_locus = atom_image
        .locus_of(&func_name)
        .expect("parked function name belongs to its image");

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
        module_locus,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let owner = sched
        .activate_portable_module(Arc::new(m))
        .expect("activate exact parked-process owner");
    let entry_function = sched.atom_table().intern("run").expect("intern run/0");
    sched.spawn_activated_module(
        owner,
        EntryPoint {
            function: entry_function,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

/// Drive the scheduler until `target` exits (or the run drains).
fn drive_until_exit(sched: &mut Scheduler, target: &DreamPid) {
    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if &pid == target => break,
            RunResult::Exception(pid, err) if &pid == target => {
                panic!("tracee raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
}

/// Register a tracee in the default session's tracees map + set its PCB flags,
/// mirroring `erlang:trace/3`.
fn install_tracee(sched: &mut Scheduler, tracee: &DreamPid, flags: u32, tracer: &DreamPid) {
    sched
        .test_with_resident_mut_preserving_membership(tracee, |proc| {
            proc.flags.trace_flags |= flags;
            proc.flags.tracer = Some(tracer.clone());
        })
        .expect("tracee exists");
    let vm = sched.vm_registries();
    let mut map = vm.trace.write().unwrap();
    let reservation = map
        .reserve_selected_tracee(0, 1)
        .expect("reserve selected tracee");
    drop(
        map.publish_selected_tracee(
            &reservation,
            tracee.clone(),
            dreamvm_trace::registry::SelectedTraceePublication::Set {
                flags,
                association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                    dreamvm_trace::registry::SelectedTraceDestination::Process(tracer.clone()),
                ),
            },
        )
        .expect("publish exact selected tracee"),
    );
}

/// Read the tracer mailbox in arrival order and render each message.
fn render_mailbox(sched: &mut Scheduler, tracer: &DreamPid) -> Vec<String> {
    sched
        .test_with_resident(tracer, |process| process.inbox.peek_all())
        .expect("tracer exists")
        .iter()
        .map(render)
        .collect()
}

// --- match-spec scenarios (trace_matchspec fixture) -------------------------

fn run_matchspec(ms_term: Term) -> Vec<String> {
    let (mut sched, module) = build_sched("trace_matchspec");
    let tracer = spawn_parked(&mut sched);

    // Install the pattern on classify/1 in the default session.
    //
    // Bump the "sessions with patterns" fast-path counter ON THIS SCHEDULER'S
    // VM directly (not via `session_pattern_count_delta`, which targets the
    // slot-scoped `CURRENT_VM` -- unset here, so it would land on the
    // process-wide fallback VM rather than the scheduler VM the interpreter
    // reads during dispatch). With the counter on the wrong VM,
    // `call_trace_active` takes its `sessions_with_patterns == 0` fast-path and
    // traces nothing.
    {
        let vm = sched.vm_registries();
        let mut map = vm.trace.write().unwrap();
        let reg = map.get_or_default_mut(0);
        reg.patterns.insert(
            MfaKey {
                module: "trace_matchspec".to_string(),
                function: "classify".to_string(),
                arity: 1,
            },
            MatchSpecValue::MatchSpec(dreamvm_term::OffHeapTerm::detach(&ms_term)),
        );
        vm.sessions_with_patterns
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    let run_fn = sched.atom_table().intern("run_classify").expect("intern");
    let tracee = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    install_tracee(&mut sched, &tracee, trace_flags::TRACE_CALLS, &tracer);
    drive_until_exit(&mut sched, &tracee);

    render_mailbox(&mut sched, &tracer)
}

// --- procs scenarios (trace_o2_events fixture) ------------------------------

/// Tags that are procs sub-events (the deterministic sequence); scheduler
/// in/out events are filtered out (they interleave non-deterministically).
const PROCS_TAGS: &[&str] = &["register", "unregister", "link", "unlink", "exit"];

fn run_procs(extra_flags: u32) -> Vec<String> {
    let (mut sched, module) = build_sched("trace_o2_events");
    let tracer = spawn_parked(&mut sched);
    let other = spawn_parked(&mut sched);

    let run_fn = sched.atom_table().intern("run").expect("intern");
    let other_term = Term::pid(other.clone());
    let tracee = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![other_term],
        },
        SpawnOpts::default(),
    );
    let flags = trace_flags::TRACE_PROCS | extra_flags;
    install_tracee(&mut sched, &tracee, flags, &tracer);
    drive_until_exit(&mut sched, &tracee);

    // Keep only the procs sub-events + exit, in order (drop scheduler in/out).
    let raw = sched
        .test_with_resident(&tracer, |process| process.inbox.peek_all())
        .expect("tracer exists");
    raw.iter()
        .filter(|t| {
            let ReprView::Tuple(elems) = t.view() else {
                return false;
            };
            // Tag is at index 2 for both `trace` (4-tuple) and `trace_ts`
            // (5-tuple) shapes.
            matches!(
                elems.get(2).map(|x| x.view()),
                Some(ReprView::Atom(a)) if PROCS_TAGS.contains(&a.atom().as_str())
            )
        })
        .map(render)
        .collect()
}

// --- dbg smoke scenario (self-driving dbg_trace_smoke fixture) --------------

fn run_dbg_smoke() -> Vec<String> {
    let (mut sched, module) = build_sched("dbg_trace_smoke");
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut result: Option<Term> = None;
    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if pid == entry => {
                result = Some(value);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }
    let value = result.expect("dbg_trace_smoke:run/0 never returned");
    list_elems(&value).iter().map(render).collect()
}

// --- seq_trace event scenario (seq_trace_events fixture) --------------------

/// Replay the `seq_trace_send_recv` scenario: a process with an active token +
/// the send/receive/print flags self-sends, receives, and prints, so the
/// node-global system seq tracer collects the three `{seq_trace, ...}` events.
///
/// Mirrors the xtask escript's `seq_trace_scenario/0`: set the system seq
/// tracer to a parked collector, run the fixture's `run/0`, drain the tracer.
fn run_seq_trace(entry_fn: &str) -> Vec<String> {
    let (mut sched, module) = build_sched("seq_trace_events");
    let tracer = spawn_parked(&mut sched);

    // Install the parked tracer as the node-global system seq tracer on the
    // scheduler's OWN VmRegistries Arc -- the one it installs into the
    // slot-scoped thread-local during `run_one`, so the in-slot
    // `deliver_external` reads the same tracer back.
    {
        let vm = sched.vm_registries();
        *vm.system_seq_tracer.write().unwrap() = Some(tracer.clone());
    }

    let run_fn = sched.atom_table().intern(entry_fn).expect("intern run");
    let tracee = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    drive_until_exit(&mut sched, &tracee);

    let events = render_mailbox(&mut sched, &tracer);

    // Clear the system seq tracer so the scenario stays isolated.
    {
        let vm = sched.vm_registries();
        *vm.system_seq_tracer.write().unwrap() = None;
    }
    events
}

/// Run one self-driving fixture and render its returned state as the scenario's
/// single oracle row.
fn run_fixture_result(fixture: &str, entry_fn: &str) -> Vec<String> {
    let (mut sched, module) = build_sched(fixture);
    let run_fn = sched
        .atom_table()
        .intern(entry_fn)
        .unwrap_or_else(|_| panic!("intern {entry_fn}"));
    let tracee = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if pid == tracee => {
                return vec![render(&value)];
            }
            RunResult::Exited(pid, reason, _) if pid == tracee => {
                panic!("{fixture}:{entry_fn}/0 exited: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == tracee => {
                panic!("{fixture}:{entry_fn}/0 raised: {err:?}");
            }
            RunResult::Drained => panic!("{fixture}:{entry_fn}/0 drained before exit"),
            _ => {}
        }
    }
    panic!("{fixture}:{entry_fn}/0 did not exit within the slot budget")
}

// ---------------------------------------------------------------------------
// Match-spec term builders (mirror the xtask escript's `scenarios/0`)
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}
fn int(n: i64) -> Term {
    Term::int(n)
}
fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}
fn list(items: Vec<Term>) -> Term {
    let mut l = Term::nil();
    for it in items.into_iter().rev() {
        l = Term::cons(it, l);
    }
    l
}

/// `[{['$1'],[{'>','$1',0}],[]}]`
fn ms_guard_gate() -> Term {
    list(vec![tuple(vec![
        list(vec![atom("$1")]),
        list(vec![tuple(vec![atom(">"), atom("$1"), int(0)])]),
        Term::nil(),
    ])])
}

/// `[{'_',[],[{return_trace}]}]`
fn ms_return_trace() -> Term {
    list(vec![tuple(vec![
        atom("_"),
        Term::nil(),
        list(vec![tuple(vec![atom("return_trace")])]),
    ])])
}

/// `[{'_',[],[{message,matched}]}]`
fn ms_message() -> Term {
    list(vec![tuple(vec![
        atom("_"),
        Term::nil(),
        list(vec![tuple(vec![atom("message"), atom("matched")])]),
    ])])
}

/// Replay one scenario by name and return its rendered canonical event lines.
fn replay(name: &str) -> Vec<String> {
    match name {
        "call_guard_gate" => run_matchspec(ms_guard_gate()),
        "call_return_trace" => run_matchspec(ms_return_trace()),
        "call_message" => run_matchspec(ms_message()),
        "procs" => run_procs(0),
        "procs_timestamp" => run_procs(trace_flags::TRACE_TS_NOW),
        "procs_monotonic_ts" => run_procs(trace_flags::TRACE_TS_MONOTONIC),
        "procs_strict_monotonic_ts" => run_procs(trace_flags::TRACE_TS_STRICT_MONOTONIC),
        "dbg_smoke" => run_dbg_smoke(),
        "self_gc_delivery" => run_fixture_result("trace_self_gc", "run"),
        "seq_trace_send_recv" => run_seq_trace("run"),
        "seq_trace_term_label" => run_seq_trace("run_term_label"),
        "seq_trace_serial_state" => run_fixture_result("seq_trace_events", "run_serial_state"),
        other => panic!(
            "trace_oracle.toml has scenario `{other}` with no DREAM replay; \
             add a `replay` arm (and an xtask escript clause) for it"
        ),
    }
}

// ---------------------------------------------------------------------------
// The differential
// ---------------------------------------------------------------------------

/// Every committed scenario must replay through DREAM to the exact normalized
/// sequence captured from OTP 29.0.5. This is the consolidated ADR-0008 trace
/// differential: one committed oracle, one assertion loop, all scenarios.
#[test]
fn dream_matches_committed_trace_oracle() {
    let oracle = load_oracle();
    assert!(
        !oracle.is_empty(),
        "trace_oracle.toml must define at least one scenario"
    );

    let mut mismatches: Vec<String> = Vec::new();
    for scenario in &oracle {
        let got = replay(&scenario.name);
        if got != scenario.events {
            mismatches.push(format!(
                "scenario `{}`:\n    expected (OTP): {:?}\n    got (DREAM):    {:?}",
                scenario.name, scenario.events, got
            ));
        }
    }

    assert!(
        mismatches.is_empty(),
        "DREAM diverges from the committed OTP trace oracle:\n{}",
        mismatches.join("\n")
    );
}
