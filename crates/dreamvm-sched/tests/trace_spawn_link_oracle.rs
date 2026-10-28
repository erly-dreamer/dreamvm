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
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::Pid;
use dreamvm_trace::flags as trace_flags;
use erly_etf::Term;

fn build_sched(fixture: &str) -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table.clone()).expect("qualified test VM clock");
    let erlang = dreamvm_loader::parse_beam(
        dreamvm_test_fixtures::otp_fixture_bytes("erlang").expect("pinned erlang wrapper"),
    )
    .expect("parse pinned erlang wrapper");
    sched
        .activate_portable_module(Arc::new(
            lower(&erlang, &bif_table).expect("lower erlang wrapper"),
        ))
        .expect("activate pinned erlang wrapper");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("trace fixture activates");
    (sched, module)
}

/// A process that parks forever, accumulating its mailbox, used as the tracer.
fn spawn_parked_tracer(sched: &mut Scheduler) -> Pid {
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
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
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
        })
        .expect("root exists");

    {
        let vm = sched.vm_registries();
        let mut registries = vm.trace.write().expect("trace registry");
        publish_tracee(
            &mut registries,
            &root_pid,
            &tracer_pid,
            trace_flags::TRACE_PROCS,
        );
    }

    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Drained => break,
            RunResult::Exception(
                pid,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if pid == root_pid => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "root raised {class:?}: {:?}, stacktrace: {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(pid, err) if pid == root_pid => {
                panic!("root raised: {err:?}");
            }
            _ => {}
        }
    }

    take_trace_messages(&mut sched, &tracer_pid)
}

/// Render a term into a compact canonical string for assertion. Concrete pids
/// collapse to `$pid` and funs to `$fun` so the assertion keys on structure,
/// not on nondeterministic identity.
fn render_term(t: &Term) -> String {
    match t {
        Term::Atom(a) => a.as_str().to_string(),
        Term::SmallInteger(n) => n.to_string(),
        Term::Integer(n) => n.to_string(),
        Term::Pid(_) => "$pid".to_string(),
        Term::Reference(_) => "$ref".to_string(),
        Term::NewFun(_) | Term::Export(_) => "$fun".to_string(),
        Term::Nil => "[]".to_string(),
        Term::Tuple(elems) => format!(
            "{{{}}}",
            elems.iter().map(render_term).collect::<Vec<_>>().join(",")
        ),
        Term::List { elements, tail } => {
            let mut items = elements.iter().map(render_term).collect::<Vec<_>>();
            if !matches!(tail.as_ref(), Term::Nil) {
                items.push(render_term(tail));
            }
            format!("[{}]", items.join(","))
        }
        other => panic!("unexpected trace payload: {other:?}"),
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
        let Term::Tuple(e) = t else {
            continue;
        };
        let what = match e.get(2) {
            Some(Term::Atom(a)) => a.as_str().to_string(),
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

fn take_trace_messages(scheduler: &mut Scheduler, tracer: &Pid) -> Vec<Term> {
    assert!(
        scheduler.test_with_resident_ops(|residents| residents.reset_receive_save(tracer)),
        "reset tracer selective receive cursor"
    );
    let mut messages = Vec::new();
    for _ in 0..200_000 {
        match scheduler.test_take_mailbox_message(tracer) {
            Ok(Some(message)) => {
                messages.push(owned_to_etf(message).expect("portable trace event"))
            }
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
            )) => {}
            Err(failure) => panic!("tracer mailbox take failed: {failure:?}"),
        }
    }
    panic!("tracer mailbox detach exceeded existing trace scheduler budget");
}

fn publish_tracee(
    registries: &mut dreamvm_trace::registry::SessionMap,
    tracee: &Pid,
    tracer: &Pid,
    flags: u32,
) {
    use dreamvm_trace::registry::{
        SelectedTraceDestination, SelectedTraceeAssociation, SelectedTraceePublication,
    };
    let reservation = registries
        .reserve_selected_tracee(0, 1)
        .expect("reserve selected tracee membership");
    let displaced = registries
        .publish_selected_tracee(
            &reservation,
            tracee.clone(),
            SelectedTraceePublication::Set {
                flags,
                association: SelectedTraceeAssociation::Direct(SelectedTraceDestination::Process(
                    tracer.clone(),
                )),
            },
        )
        .expect("publish selected tracee membership");
    assert!(
        displaced.is_none(),
        "fresh tracee has no previous association"
    );
}
