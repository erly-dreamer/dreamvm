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
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{OwnedTerm, Pid as DreamPid};
use dreamvm_trace::flags as trace_flags;
use dreamvm_trace::registry::{MatchSpecValue, MfaKey};
use erly_etf::Term;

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
    match &t {
        Term::Atom(a) => a.as_str().to_string(),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => integer(t).to_string(),
        Term::Pid(_) => "$pid".to_string(),
        Term::Reference(_) => "$ref".to_string(),
        Term::Nil => "[]".to_string(),
        Term::Tuple(elems) => {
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
        Term::List { .. } => {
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
            &elems[0],
            Term::Atom(a) if a.as_str() == "trace_ts"
        )
}

/// Map a timestamp element to its shape placeholder, mirroring the escript's
/// `ts_shape/1`: `{MS,S,US}` -> `$ts_now`, `{Time,Unique}` -> `$ts_strict`,
/// bare integer -> `$ts_mono`.
fn ts_shape(t: &Term) -> String {
    match &t {
        Term::Tuple(e) if e.len() == 3 => "$ts_now".to_string(),
        Term::Tuple(e) if e.len() == 2 => "$ts_strict".to_string(),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => "$ts_mono".to_string(),
        other => panic!("trace oracle: unexpected timestamp shape: {other:?}"),
    }
}

/// Collect a proper list's elements into a `Vec`.
fn list_elems(t: &Term) -> Vec<Term> {
    match t {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        other => panic!("trace oracle: improper list in trace message: {other:?}"),
    }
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
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let owner = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, owner)
}

/// Spawn a process that parks immediately (waits forever) so its mailbox
/// accumulates messages without being consumed -- used for the tracer and for
/// the `Other` link target in the procs scenarios.
fn spawn_parked(sched: &mut Scheduler) -> DreamPid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .expect("parse real waiting fixture");
    let module = lower(&repr, &BifTable::new()).expect("lower real waiting fixture");
    let owner = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate real tracer owner");
    let function = sched
        .atom_table()
        .intern("watched")
        .expect("intern waiting entry");
    let pid = sched.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Waiting(waiting) if waiting == pid => return pid,
            RunResult::Exited(exited, reason, value) if exited == pid => panic!(
                "tracer startup exited {reason:?}: {:?}",
                owned_to_etf(value)
            ),
            RunResult::Exception(
                exited,
                dreamvm_sched::InterpError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "tracer startup raised {class:?}: {:?}, stacktrace: {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("tracer startup failed: {error:?}")
            }
            _ => {}
        }
    }
    panic!("real tracer did not reach its receive park");
}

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
    take_messages(sched, tracer).iter().map(render).collect()
}

// --- match-spec scenarios (trace_matchspec fixture) -------------------------

fn run_matchspec(ms_term: Term) -> Vec<String> {
    let (mut sched, module) = build_sched("trace_matchspec");
    let tracer = spawn_parked(&mut sched);

    let program = compile_pattern(&mut sched, ms_term);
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
        reg.local_patterns.insert(
            MfaKey {
                module: "trace_matchspec".to_string(),
                function: "classify".to_string(),
                arity: 1,
            },
            MatchSpecValue::MatchSpec(program),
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
    let other_term = owned_pid(&mut sched, other.clone());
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
    let raw = take_messages(&mut sched, &tracer);
    raw.iter()
        .filter(|t| {
            let Term::Tuple(elems) = &t else {
                return false;
            };
            // Tag is at index 2 for both `trace` (4-tuple) and `trace_ts`
            // (5-tuple) shapes.
            matches!(
                elems.get(2),
                Some(Term::Atom(a)) if PROCS_TAGS.contains(&a.as_str())
            )
        })
        .map(render)
        .collect()
}

// --- dbg smoke scenario (self-driving dbg_trace_smoke fixture) --------------

fn run_dbg_smoke() -> Vec<String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("trace fixture runtime");
    let _entered = runtime.enter();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    for name in ["erlang", "lists"] {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name).expect("pinned trace wrapper");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned wrapper");
        let module = lower(&repr, &bifs).expect("lower pinned wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate pinned wrapper");
    }
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("dbg_trace_smoke"))
        .expect("parse dbg trace fixture");
    let module = sched
        .activate_portable_module(Arc::new(lower(&repr, &bifs).expect("lower dbg fixture")))
        .expect("activate dbg fixture");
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
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if pid == entry =>
            {
                result = Some(owned_to_etf(value).expect("portable fixture result"));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 raised: {err:?}");
            }
            RunResult::Exception(
                pid,
                dreamvm_sched::InterpError::OwnedUncaughtException(exception),
            ) => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "dbg trace child {pid:?} raised {class:?} ({flags:?}): {:?}, stacktrace: {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(pid, error) => panic!("dbg trace child {pid:?} raised {error:?}"),
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Abnormal(reason), _) => {
                panic!(
                    "dbg trace child {pid:?} exits abnormally: {:?}",
                    owned_to_etf(reason)
                )
            }
            RunResult::Drained => std::thread::yield_now(),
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
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("self-driving trace runtime");
    let _entered = runtime.enter();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    let repr = dreamvm_loader::parse_beam(
        dreamvm_test_fixtures::otp_fixture_bytes("erlang").expect("pinned erlang wrapper"),
    )
    .expect("parse erlang wrapper");
    sched
        .activate_portable_module(Arc::new(lower(&repr, &bifs).expect("lower erlang wrapper")))
        .expect("activate erlang wrapper");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
        .expect("parse self-driving trace fixture");
    let module = sched
        .activate_portable_module(Arc::new(lower(&repr, &bifs).expect("lower trace fixture")))
        .expect("activate self-driving trace fixture");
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
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if pid == tracee =>
            {
                return vec![render(
                    &owned_to_etf(value).expect("portable fixture result"),
                )];
            }
            RunResult::Exited(pid, reason, _) if pid == tracee => {
                panic!("{fixture}:{entry_fn}/0 exited: {reason:?}");
            }
            RunResult::Exception(
                pid,
                dreamvm_sched::InterpError::OwnedUncaughtException(exception),
            ) => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "{fixture}:{entry_fn}/0 process {pid:?} raised {class:?} ({flags:?}): {:?}, stacktrace: {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(pid, err) if pid == tracee => {
                panic!("{fixture}:{entry_fn}/0 raised: {err:?}");
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("{fixture}:{entry_fn}/0 did not exit within the slot budget")
}

// ---------------------------------------------------------------------------
// Match-spec term builders (mirror the xtask escript's `scenarios/0`)
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}
fn int(n: i64) -> Term {
    Term::Integer(i32::try_from(n).expect("fixture integer fits i32"))
}
fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}
fn list(items: Vec<Term>) -> Term {
    Term::List {
        elements: items,
        tail: Box::new(Term::Nil),
    }
}

/// `[{['$1'],[{'>','$1',0}],[]}]`
fn ms_guard_gate() -> Term {
    list(vec![tuple(vec![
        list(vec![atom("$1")]),
        list(vec![tuple(vec![atom(">"), atom("$1"), int(0)])]),
        Term::Nil,
    ])])
}

/// `[{'_',[],[{return_trace}]}]`
fn ms_return_trace() -> Term {
    list(vec![tuple(vec![
        atom("_"),
        Term::Nil,
        list(vec![tuple(vec![atom("return_trace")])]),
    ])])
}

/// `[{'_',[],[{message,matched}]}]`
fn ms_message() -> Term {
    list(vec![tuple(vec![
        atom("_"),
        Term::Nil,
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
        "seq_trace_spawn" => run_seq_trace("run_spawn_events"),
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

fn compile_pattern(
    scheduler: &mut Scheduler,
    term: Term,
) -> dreamvm_trace::registry::SelectedTraceMatchProgramRef {
    struct PreparedInput(dreamvm_etf::SelectedEtfTermBuildRecipe);
    impl dreamvm_error::ResumeRecipe for PreparedInput {
        fn resume(
            self: Box<Self>,
            context: &mut dreamvm_error::ResumeContext<'_>,
        ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
            let plan = self.0.prepare_plan().map_err(|_| {
                dreamvm_error::ResumeFailure::new(dreamvm_error::ResumeFailureKind::Build, false)
            })?;
            context.return_prepared_term(plan)
        }
    }
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &term,
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(100_000, 4 * 1024 * 1024),
    )
    .expect("prepare exact VM match-spec input");
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(Box::new(PreparedInput(recipe)))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        scheduler,
        dreamvm_fiber::FiberFuture::new(coroutine, "match-spec-input".to_owned()),
    );
    let mut source = None;
    for _ in 0..2_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                source = Some(value);
                break;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("match-spec input producer raised: {error:?}")
            }
            _ => {}
        }
    }
    let mut compiler = dreamvm_ets::SelectedTraceMatchCompileWorkspace::new(
        source.expect("match-spec input producer completes"),
        dreamvm_bif_traits::TraceMatchSpecTarget::Call,
    );
    loop {
        match compiler.resume(64).expect("compile actual match-spec") {
            dreamvm_ets::SelectedTraceMatchCompileProgress::Pending { .. } => {}
            dreamvm_ets::SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                compiler
                    .reserve_capacity(required)
                    .expect("reserve canonical compiler storage")
            }
            dreamvm_ets::SelectedTraceMatchCompileProgress::Ready { program, .. } => {
                return dreamvm_trace::registry::SelectedTraceMatchProgramRef::new(program);
            }
        }
    }
}

fn integer(value: &Term) -> i64 {
    match value {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        Term::BigInt(value) => {
            let magnitude = value
                .digits
                .iter()
                .rev()
                .try_fold(0_i128, |n, byte| {
                    n.checked_mul(256)?.checked_add(i128::from(*byte))
                })
                .expect("timestamp magnitude fits i128");
            let signed = if value.sign == erly_etf::Sign::Negative {
                -magnitude
            } else {
                magnitude
            };
            i64::try_from(signed).expect("timestamp fits i64")
        }
        other => panic!("expected integer, got {other:?}"),
    }
}
fn take_messages(scheduler: &mut Scheduler, tracer: &DreamPid) -> Vec<Term> {
    assert!(
        scheduler.test_with_resident_ops(|residents| residents.reset_receive_save(tracer)),
        "reset tracer selective receive cursor"
    );
    let mut messages = Vec::new();
    for _ in 0..50_000 {
        match scheduler.test_take_mailbox_message(tracer) {
            Ok(Some(message)) => {
                messages.push(owned_to_etf(message).expect("portable trace event"))
            }
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(failure) => panic!("tracer mailbox take failed: {failure:?}"),
        }
    }
    panic!("tracer mailbox detach exceeded existing trace scheduler budget");
}
fn owned_pid(scheduler: &mut Scheduler, identity: DreamPid) -> OwnedTerm {
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let value = builder.pid(identity)?;
            builder.select_result(value)
        }))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        scheduler,
        dreamvm_fiber::FiberFuture::new(coroutine, "trace-pid-input".to_owned()),
    );
    for _ in 0..2_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("PID input producer raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("PID input producer did not complete");
}
