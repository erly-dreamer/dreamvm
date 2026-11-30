#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Systematized ADR 0008 Trace & `seq_trace` Differential Oracle (`trace_oracle.toml`: `13 / 13`
//! scenarios) replayed across **both** `dreamvm-core-exec` (Interpreter) and `dreamvm-core-jit`
//! (Cranelift JIT with `gate_bits::JIT_EXCLUDE` coexistence).

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::path::Path;
use std::sync::Arc;

use dreamvm_core_actor::{Actor, DetachedTerm, SignalEnvelope, actor_trace_flags};
use dreamvm_core_code::CodeModule;
use dreamvm_core_code::breakpoints::{BreakClasses, BreakOp, BreakpointChange, TraceMatch};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::match_spec::{CompiledTraceMatchSpec, Permissions};
use dreamvm_core_jit::JitEngine;
use dreamvm_core_word::RawWord;
use erly_etf::Term;
use micro_oracle_harness::{DualExecOutcome, MicroCoreHarness, etf_to_raw_word, raw_word_to_etf};

#[derive(Debug)]
struct TraceScenario {
    name: String,
    fixture: String,
    events: Vec<String>,
}

/// The legacy session's `local` call trace with `spec`.
fn local_trace(spec: Arc<CompiledTraceMatchSpec>) -> BreakpointChange {
    BreakpointChange {
        session: None,
        op: BreakOp::Set,
        classes: BreakClasses {
            local: true,
            ..BreakClasses::default()
        },
        spec: TraceMatch {
            compiled: spec,
            source: None,
        },
        meta_tracer: RawWord::nil(),
    }
}

fn load_trace_oracle() -> Vec<TraceScenario> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracles/trace_oracle.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let value: toml::Value = toml::from_str(&text).expect("parse trace_oracle.toml");
    let scenarios = value
        .get("scenarios")
        .and_then(|s| s.as_array())
        .expect("[[scenarios]] array");
    scenarios
        .iter()
        .map(|s| TraceScenario {
            name: s
                .get("name")
                .and_then(|n| n.as_str())
                .expect("scenario name")
                .to_string(),
            fixture: s
                .get("fixture")
                .and_then(|f| f.as_str())
                .expect("scenario fixture")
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

// ============================================================================
// Canonical Normalized Renderer (byte-identical to `trace_oracle.rs` & xtask)
// ============================================================================

fn render(t: &Term) -> String {
    match t {
        Term::Atom(a) => a.as_str().to_string(),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => integer(t).to_string(),
        Term::Pid(_) => "$pid".to_string(),
        Term::Reference(_) => "$ref".to_string(),
        Term::Nil => "[]".to_string(),
        Term::Tuple(elems) => {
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

fn is_trace_ts(elems: &[Term]) -> bool {
    elems.len() == 5 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "trace_ts")
}

fn ts_shape(t: &Term) -> String {
    match t {
        Term::Tuple(e) if e.len() == 3 => "$ts_now".to_string(),
        Term::Tuple(e) if e.len() == 2 => "$ts_strict".to_string(),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => "$ts_mono".to_string(),
        other => panic!("trace oracle: unexpected timestamp shape: {other:?}"),
    }
}

fn list_elems(t: &Term) -> Vec<Term> {
    match t {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        other => panic!("trace oracle: improper list in trace message: {other:?}"),
    }
}

fn integer(value: &Term) -> i64 {
    match value {
        Term::SmallInteger(v) => i64::from(*v),
        Term::Integer(v) => i64::from(*v),
        Term::BigInt(v) => {
            let mag = v
                .digits
                .iter()
                .rev()
                .try_fold(0_i128, |n, b| {
                    n.checked_mul(256)?.checked_add(i128::from(*b))
                })
                .expect("timestamp fits i128");
            let signed = if v.sign == erly_etf::Sign::Negative {
                -mag
            } else {
                mag
            };
            i64::try_from(signed).expect("timestamp fits i64")
        }
        other => panic!("expected integer, got {other:?}"),
    }
}

// ============================================================================
// Dual-Engine Replay Helpers (`SimCluster` Interp + Cranelift JIT)
// ============================================================================

fn atom_term(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}

fn int_term(n: i32) -> Term {
    Term::Integer(n)
}

fn tuple_term(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn list_term(items: Vec<Term>) -> Term {
    Term::List {
        elements: items,
        tail: Box::new(Term::Nil),
    }
}

fn ms_guard_gate() -> Term {
    list_term(vec![tuple_term(vec![
        list_term(vec![atom_term("$1")]),
        list_term(vec![tuple_term(vec![
            atom_term(">"),
            atom_term("$1"),
            int_term(0),
        ])]),
        Term::Nil,
    ])])
}

fn ms_return_trace() -> Term {
    list_term(vec![tuple_term(vec![
        atom_term("_"),
        Term::Nil,
        list_term(vec![tuple_term(vec![atom_term("return_trace")])]),
    ])])
}

fn ms_message() -> Term {
    list_term(vec![tuple_term(vec![
        atom_term("_"),
        Term::Nil,
        list_term(vec![tuple_term(vec![
            atom_term("message"),
            atom_term("matched"),
        ])]),
    ])])
}

fn compile_ms_term(harness: &MicroCoreHarness, ms_term: &Term) -> Arc<CompiledTraceMatchSpec> {
    let dummy_mod = Arc::new(CodeModule::new(
        1,
        &[],
        harness.code_server.global_literals(),
        &[],
        0,
    ));
    let mut scratch = Actor::new_beam(RawWord::pid(1, 1), dummy_mod, 512, 0);
    let ms_word = etf_to_raw_word(&mut scratch, &harness.atoms, ms_term);
    let (res, _) = scratch
        .exec
        .heap
        .with_heap_mut(|h| {
            CompiledTraceMatchSpec::compile_from_heap(h, &harness.atoms, ms_word, Permissions::CALL)
        })
        .expect("compile_from_heap workspace");
    Arc::new(res.expect("valid oracle trace match-spec"))
}

fn step_cluster_until_exit(
    cluster: &mut SimCluster,
    mut jit: Option<&mut JitEngine>,
    target: RawWord,
    label: &str,
) {
    let max_turns = 10_000usize;
    for turn in 0..max_turns {
        if let Some(rec) = cluster.completed_record(target) {
            if let Some((cls, rsn)) = rec.uncaught_exception {
                panic!("tracee {label} raised uncaught ({cls}): {rsn:?}");
            }
            return;
        }
        let stepped = if let Some(je) = jit.as_deref_mut() {
            let t = je
                .run_sim_cluster_until_quiescent(cluster, 1_000, 1)
                .unwrap_or_else(|e| panic!("JIT error in {label}: {e}"));
            t > 0
        } else {
            cluster.step_one_cluster_turn(1_000)
        };
        if !stepped && cluster.completed_record(target).is_some() {
            return;
        }
        if !stepped {
            break;
        }
        assert!(
            turn + 1 < max_turns,
            "exceeded max_turns ({max_turns}) waiting for {label}"
        );
    }
    assert!(
        cluster.completed_record(target).is_some(),
        "tracee {label} did not complete before cluster quiescence"
    );
}

fn drain_actor_mailbox_etf(cluster: &mut SimCluster, target_pid: RawWord) -> Vec<Term> {
    for shard in &mut cluster.shards {
        shard.drain_spawns_and_signals();
    }
    let (sched_id, _, slot_idx) = target_pid.as_pid().expect("valid tracer pid");
    let actor = cluster.shards[sched_id as usize].slots[slot_idx as usize]
        .as_mut()
        .expect("parked tracer actor must still be alive");
    let mut msgs = Vec::new();
    while let Some(w) = actor
        .exec
        .mailbox
        .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
    {
        let term = actor
            .exec
            .heap
            .with_turn_read(w, |read, _| raw_word_to_etf(read, &cluster.atoms, w))
            .expect("TurnRead on tracer mailbox message");
        msgs.push(term);
    }
    msgs
}

fn replay_matchspec_dual(ms_term: Term) -> Vec<String> {
    let mut harness = MicroCoreHarness::new();
    harness.load_shared_fixture("waiting_suspend");
    harness.load_shared_fixture("trace_matchspec");

    let m_atom = harness.atoms.intern("trace_matchspec");
    let f_atom = harness.atoms.intern("classify");
    let spec = compile_ms_term(&harness, &ms_term);
    let matched = harness.code_server.set_breakpoints(
        &local_trace(spec),
        Some(m_atom),
        Some(f_atom),
        Some(1),
    );
    assert_eq!(matched, 1, "trace_matchspec:classify/1 must match");

    let run_one = |jit_opt: Option<&mut JitEngine>| -> Vec<String> {
        let mut cluster = SimCluster::with_code_and_atoms(
            1,
            0x7ACE_0001,
            Arc::clone(&harness.code_server),
            Arc::clone(&harness.atoms),
        );
        let tracer = cluster.spawn_beam_mfa("waiting_suspend", "watched", &[]);
        // Park tracer at `receive` first.
        let _ = cluster.run_until_quiescent(1_000, 100);

        let tracee = cluster.spawn_beam_mfa("trace_matchspec", "run_classify", &[]);
        assert!(cluster.dir.send_signal(
            tracee,
            SignalEnvelope::SetTrace {
                caller: tracer,
                session: None,
                how: true,
                mask: actor_trace_flags::TF_CALL,
                explicit_tracer: Some(tracer),
                acknowledge: false,
            },
        ));
        step_cluster_until_exit(&mut cluster, jit_opt, tracee, "trace_matchspec");
        drain_actor_mailbox_etf(&mut cluster, tracer)
            .iter()
            .map(render)
            .collect()
    };

    let interp_events = run_one(None);
    // Compile `waiting_suspend` & `trace_matchspec` on Cranelift JIT (`ADR 0008`), proving
    // `JIT_EXCLUDE` routes the traced `trace_matchspec` actor to Interp while uninstrumented
    // peers execute native RX machine code!
    let wait_id = harness
        .code_server
        .active_id_of(harness.atoms.intern("waiting_suspend"))
        .unwrap();
    let tm_id = harness.code_server.active_id_of(m_atom).unwrap();
    harness
        .jit
        .get_or_compile(&harness.code_server, wait_id)
        .expect("JIT compile waiting_suspend");
    harness
        .jit
        .get_or_compile(&harness.code_server, tm_id)
        .expect("JIT compile trace_matchspec");
    let jit_events = run_one(Some(&mut harness.jit));
    assert!(harness.jit.compiled_module(wait_id).is_some());
    assert!(harness.jit.compiled_module(tm_id).is_some());
    assert_eq!(interp_events, jit_events, "Interp vs JIT trace mismatch");
    interp_events
}

const PROCS_TAGS: &[&str] = &["register", "unregister", "link", "unlink", "exit"];

fn replay_procs_dual(extra_ts_flags: u32) -> Vec<String> {
    let mut harness = MicroCoreHarness::new();
    harness.load_shared_fixture("waiting_suspend");
    harness.load_shared_fixture("trace_o2_events");

    let run_one = |jit_opt: Option<&mut JitEngine>| -> Vec<String> {
        let mut cluster = SimCluster::with_code_and_atoms(
            1,
            0x7ACE_0002,
            Arc::clone(&harness.code_server),
            Arc::clone(&harness.atoms),
        );
        let tracer = cluster.spawn_beam_mfa("waiting_suspend", "watched", &[]);
        let other = cluster.spawn_beam_mfa("waiting_suspend", "watched", &[]);
        let _ = cluster.run_until_quiescent(1_000, 100);

        let tracee =
            cluster.spawn_beam_mfa("trace_o2_events", "run", &[DetachedTerm::immediate(other)]);
        assert!(cluster.dir.send_signal(
            tracee,
            SignalEnvelope::SetTrace {
                caller: tracer,
                session: None,
                how: true,
                mask: actor_trace_flags::TF_PROCS | extra_ts_flags,
                explicit_tracer: Some(tracer),
                acknowledge: false,
            },
        ));
        step_cluster_until_exit(&mut cluster, jit_opt, tracee, "trace_o2_events");
        drain_actor_mailbox_etf(&mut cluster, tracer)
            .iter()
            .filter(|t| {
                let Term::Tuple(elems) = t else {
                    return false;
                };
                matches!(
                    elems.get(2),
                    Some(Term::Atom(a)) if PROCS_TAGS.contains(&a.as_str())
                )
            })
            .map(render)
            .collect()
    };

    let interp_events = run_one(None);
    let jit_events = run_one(Some(&mut harness.jit));
    let o2_id = harness
        .code_server
        .active_id_of(harness.atoms.intern("trace_o2_events"))
        .unwrap();
    assert!(
        harness.jit.compiled_module(o2_id).is_some(),
        "trace_o2_events must execute native Cranelift RX machine code"
    );
    assert_eq!(
        interp_events, jit_events,
        "Interp vs JIT procs trace mismatch"
    );
    interp_events
}

fn replay_dbg_smoke_dual() -> Vec<String> {
    let mut harness = MicroCoreHarness::new();
    harness.load_shared_fixture("dbg_trace_smoke");
    match harness.call_dual("dbg_trace_smoke", "run", &[], true) {
        DualExecOutcome::Value(val) => list_elems(&val).iter().map(render).collect(),
        other => panic!("dbg_trace_smoke:run/0 unexpected outcome: {other:?}"),
    }
}

fn replay_fixture_result_dual(fixture: &str, entry_fn: &str) -> Vec<String> {
    let mut harness = MicroCoreHarness::new();
    harness.load_shared_fixture(fixture);
    match harness.call_dual(fixture, entry_fn, &[], true) {
        DualExecOutcome::Value(val) => vec![render(&val)],
        other => panic!("{fixture}:{entry_fn}/0 unexpected outcome: {other:?}"),
    }
}

fn replay_seq_trace_dual(entry_fn: &str) -> Vec<String> {
    let mut harness = MicroCoreHarness::new();
    harness.load_shared_fixture("waiting_suspend");
    harness.load_shared_fixture("seq_trace_events");

    let run_one = |jit_opt: Option<&mut JitEngine>| -> Vec<String> {
        let mut cluster = SimCluster::with_code_and_atoms(
            1,
            0x7ACE_0003,
            Arc::clone(&harness.code_server),
            Arc::clone(&harness.atoms),
        );
        let tracer = cluster.spawn_beam_mfa("waiting_suspend", "watched", &[]);
        let _ = cluster.run_until_quiescent(1_000, 100);
        cluster.dir.set_system_seq_tracer(Some(tracer));

        let tracee = cluster.spawn_beam_mfa("seq_trace_events", entry_fn, &[]);
        step_cluster_until_exit(&mut cluster, jit_opt, tracee, entry_fn);
        cluster.dir.set_system_seq_tracer(None);
        drain_actor_mailbox_etf(&mut cluster, tracer)
            .iter()
            .map(render)
            .collect()
    };

    let interp_events = run_one(None);
    let jit_events = run_one(Some(&mut harness.jit));
    let seq_id = harness
        .code_server
        .active_id_of(harness.atoms.intern("seq_trace_events"))
        .unwrap();
    assert!(
        harness.jit.compiled_module(seq_id).is_some(),
        "seq_trace_events must execute native Cranelift RX machine code"
    );
    assert_eq!(
        interp_events, jit_events,
        "Interp vs JIT seq_trace mismatch"
    );
    interp_events
}

/// Replays scenario `name`, returning the fixture module it drives and the normalized result.
fn replay_scenario_dual(name: &str) -> (&'static str, Vec<String>) {
    match name {
        "call_guard_gate" => ("trace_matchspec", replay_matchspec_dual(ms_guard_gate())),
        "call_return_trace" => ("trace_matchspec", replay_matchspec_dual(ms_return_trace())),
        "call_message" => ("trace_matchspec", replay_matchspec_dual(ms_message())),
        "procs" => ("trace_o2_events", replay_procs_dual(0)),
        "procs_timestamp" => (
            "trace_o2_events",
            replay_procs_dual(actor_trace_flags::TF_TS_NOW),
        ),
        "procs_monotonic_ts" => (
            "trace_o2_events",
            replay_procs_dual(actor_trace_flags::TF_TS_MONO),
        ),
        "procs_strict_monotonic_ts" => (
            "trace_o2_events",
            replay_procs_dual(actor_trace_flags::TF_TS_STRICT),
        ),
        "dbg_smoke" => ("dbg_trace_smoke", replay_dbg_smoke_dual()),
        "self_gc_delivery" => (
            "trace_self_gc",
            replay_fixture_result_dual("trace_self_gc", "run"),
        ),
        "seq_trace_send_recv" => ("seq_trace_events", replay_seq_trace_dual("run")),
        "seq_trace_term_label" => ("seq_trace_events", replay_seq_trace_dual("run_term_label")),
        "seq_trace_spawn" => (
            "seq_trace_events",
            replay_seq_trace_dual("run_spawn_events"),
        ),
        "seq_trace_serial_state" => (
            "seq_trace_events",
            replay_fixture_result_dual("seq_trace_events", "run_serial_state"),
        ),
        other => panic!("unknown scenario `{other}` in trace_oracle.toml"),
    }
}

#[test]
fn all_13_trace_oracle_scenarios_match_otp29_across_interp_and_cranelift_jit() {
    let oracle = load_trace_oracle();
    assert_eq!(
        oracle.len(),
        13,
        "expected all 13 committed trace_oracle scenarios"
    );
    let names: std::collections::BTreeSet<&str> = oracle.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names.len(),
        13,
        "trace_oracle.toml scenario names must be unique"
    );

    let mut mismatches = Vec::new();
    for scenario in &oracle {
        let (fixture, got) = replay_scenario_dual(&scenario.name);
        assert_eq!(
            fixture, scenario.fixture,
            "scenario `{}` replays a different fixture than trace_oracle.toml names",
            scenario.name
        );
        if got != scenario.events {
            mismatches.push(format!(
                "scenario `{}`:\n    expected (pinned OTP): {:?}\n    got (DREAM):           {:?}",
                scenario.name, scenario.events, got
            ));
        }
    }

    assert!(
        mismatches.is_empty(),
        "DREAM diverges from the committed pinned-OTP trace_oracle.toml:\n{}",
        mismatches.join("\n")
    );
}

#[test]
fn exception_trace_caught_and_uncaught_match_otp29() {
    let mut harness = MicroCoreHarness::new();
    harness.load_shared_fixture("waiting_suspend");
    harness.load_shared_fixture("trace_matchspec");

    let ms_exc = list_term(vec![tuple_term(vec![
        atom_term("_"),
        Term::Nil,
        list_term(vec![tuple_term(vec![atom_term("exception_trace")])]),
    ])]);
    let m_atom = harness.atoms.intern("trace_matchspec");
    let f_atom = harness.atoms.intern("boom");
    let spec = compile_ms_term(&harness, &ms_exc);
    assert_eq!(
        harness.code_server.set_breakpoints(
            &local_trace(spec),
            Some(m_atom),
            Some(f_atom),
            Some(1)
        ),
        1
    );

    for (entry_fn, allow_uncaught, expected) in [
        (
            "run_boom_caught",
            false,
            vec![
                "{trace,$pid,call,{trace_matchspec,boom,[7]}}",
                "{trace,$pid,exception_from,{trace_matchspec,boom,1},{error,{boom,7}}}",
            ],
        ),
        (
            "run_boom_uncaught",
            true,
            vec![
                "{trace,$pid,call,{trace_matchspec,boom,[9]}}",
                "{trace,$pid,exception_from,{trace_matchspec,boom,1},{error,{boom,9}}}",
            ],
        ),
    ] {
        let mut cluster = SimCluster::with_code_and_atoms(
            1,
            0x7ACE_9999,
            Arc::clone(&harness.code_server),
            Arc::clone(&harness.atoms),
        );
        let tracer = cluster.spawn_beam_mfa("waiting_suspend", "watched", &[]);
        let _ = cluster.run_until_quiescent(1_000, 100);
        let tracee = cluster.spawn_beam_mfa("trace_matchspec", entry_fn, &[]);
        assert!(cluster.dir.send_signal(
            tracee,
            SignalEnvelope::SetTrace {
                caller: tracer,
                session: None,
                how: true,
                mask: actor_trace_flags::TF_CALL,
                explicit_tracer: Some(tracer),
                acknowledge: false,
            },
        ));
        for _ in 0..5_000 {
            if cluster.completed_record(tracee).is_some() {
                break;
            }
            if !harness
                .jit
                .run_sim_cluster_until_quiescent(&mut cluster, 1_000, 1)
                .map(|n| n > 0)
                .unwrap()
            {
                break;
            }
        }
        let rec = cluster.completed_record(tracee).expect("tracee exited");
        if !allow_uncaught {
            assert!(rec.uncaught_exception.is_none());
        } else {
            assert!(rec.uncaught_exception.is_some());
        }
        let got: Vec<String> = drain_actor_mailbox_etf(&mut cluster, tracer)
            .iter()
            .map(render)
            .collect();
        assert_eq!(got, expected, "mismatch on {entry_fn}");
    }
}
