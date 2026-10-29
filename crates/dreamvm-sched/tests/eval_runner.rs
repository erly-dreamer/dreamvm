#![cfg(feature = "beam")]

//! End-to-end proof of the off-VM `eval` substrate primitive
//! (`Scheduler::eval_handle` -> `HostOp::Eval` -> transient BEAM-visible runner
//! -> channel-alias reply). This is the R4 eval helper backing `Node::eval`.
//!
//! It exercises the SUBSTRATE the same shape a real off-VM caller (a `Node`
//! handle on a tokio task) uses: mint a channel alias, deposit a reply sender,
//! queue a `HostOp::Eval` on the bounded external-ingress lane, and receive the
//! outcome through the alias. Here the "off-VM caller" is the test body driving
//! the run loop; the evaluated code is a REAL `.beam` fixture compiled by the
//! `mise`-pinned OTP 29 `erlc`, run on a REAL `Scheduler` through the REAL
//! `HostOp` drain + transient-runner machinery. Nothing is stubbed.
//!
//! The eval reply preserves returns and raised exceptions separately:
//!
//! - `eval_probe:add(7, 35)` returns the owned value `42`
//! - `eval_probe:boom()` raises `exit:byebye` with its authored source frame
//! - an unresolvable target raises `error:undef` with its exact MFA frame
//!
//! A timed-out eval (`CancelChannelAlias`) unregisters the alias -- closing the caller's
//! reply channel -- and kills the runner.
//!
//! Skips when the pinned `erlc` is absent, matching the repo's other
//! erlc-gated tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{CompletionSender, SelectedEvalCompletion};
use dreamvm_sched::Scheduler;
use erly_etf::Term;
use erly_symbols::Atom;
use tokio::sync::oneshot;

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-eval-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

// `stuck/0` parks forever (a receive with no matching message): the runner an
// eval-timeout must be able to KILL. `boom/0` raises so the crash routes through
// the same reply channel as a value.
const PROBE_SRC: &str = "\
-module(eval_probe).
-export([add/2, boom/0, throwy/0, stuck/0]).
add(A, B) -> A + B.
boom() -> erlang:exit(byebye).
throwy() -> erlang:throw(tossed).
stuck() -> receive after infinity -> ok end.
";

fn scheduler_with_probe(dir: &Path, erlc: &Path) -> Scheduler {
    let erl = dir.join("eval_probe.erl");
    std::fs::write(&erl, PROBE_SRC).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for eval_probe");

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let bytes = std::fs::read(dir.join("eval_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule =
        lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).expect("lower");
    sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact eval owner");
    sched
}

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

/// The same purpose-specific owned completion route used by Node eval.
fn reply_channel() -> (CompletionSender, oneshot::Receiver<SelectedEvalCompletion>) {
    let (tx, rx) = oneshot::channel();
    let sender = CompletionSender::new_eval(move |terminal| {
        let _ = tx.send(terminal);
    });
    (sender, rx)
}

fn pump_until_term(
    sched: &mut Scheduler,
    mut rx: oneshot::Receiver<SelectedEvalCompletion>,
) -> SelectedEvalCompletion {
    for _ in 0..10_000 {
        let _ = sched.run_one();
        match rx.try_recv() {
            Ok(terminal) => return terminal,
            Err(oneshot::error::TryRecvError::Empty) => continue,
            Err(oneshot::error::TryRecvError::Closed) => {
                panic!("eval reply channel closed with no value")
            }
        }
    }
    panic!("eval did not resolve within the slot budget");
}

fn eval(sched: &mut Scheduler, function: &str, args: Vec<i64>) -> SelectedEvalCompletion {
    let handle = sched.eval_handle();
    let alias = handle.mint_alias().expect("mint live eval alias");
    let (sender, rx) = reply_channel();
    handle
        .try_request(
            alias,
            sender,
            atom("eval_probe"),
            atom(function),
            args.into_iter()
                .map(dreamvm_nif::EncodeSource::from_owned)
                .collect(),
        )
        .expect("eval queued");
    pump_until_term(sched, rx)
}

/// Project the typed eval terminal for assertions. The alias remains the
/// channel routing authority; its reference is not part of this completion.
fn outcome(reply: SelectedEvalCompletion) -> Term {
    match reply {
        SelectedEvalCompletion::Return(value) => Term::Tuple(vec![
            Term::Atom(atom("return")),
            dreamvm_etf::owned_to_etf(value).expect("project eval result"),
        ]),
        SelectedEvalCompletion::Raise {
            class,
            reason,
            stacktrace,
        } => Term::Tuple(vec![
            Term::Atom(atom("raise")),
            Term::Atom(atom(match class {
                dreamvm_error::Class::Error => "error",
                dreamvm_error::Class::Exit => "exit",
                dreamvm_error::Class::Throw => "throw",
            })),
            dreamvm_etf::owned_to_etf(reason).expect("project exact reason"),
            dreamvm_etf::owned_to_etf(stacktrace).expect("project exact trace"),
        ]),
        SelectedEvalCompletion::SystemLimit => panic!("eval result construction refused"),
    }
}

fn as_int(t: &Term) -> i64 {
    match t {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        other => panic!("expected an integer, got {other:?}"),
    }
}

fn as_atom(t: &Term) -> String {
    match t {
        Term::Atom(a) => a.as_str().to_string(),
        other => panic!("expected an atom, got {other:?}"),
    }
}

#[test]
fn eval_of_a_real_mfa_routes_the_value_through_the_alias() {
    on_beam_stack(
        "eval_of_a_real_mfa_routes_the_value_through_the_alias",
        eval_of_a_real_mfa_routes_the_value_through_the_alias_on_stack,
    );
}

fn eval_of_a_real_mfa_routes_the_value_through_the_alias_on_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("value");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // add(7, 35) == 42, evaluated on a fresh BEAM-visible runner off-VM.
    let reply = eval(&mut sched, "add", vec![7, 35]);
    let wire = outcome(reply);
    let Term::Tuple(parts) = &wire else {
        panic!("expected {{return, 42}}, got {wire:?}");
    };
    assert_eq!(as_atom(&parts[0]), "return");
    assert_eq!(as_int(&parts[1]), 42, "eval of add/2 must return 42");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_raise_preserves_class_reason_and_stacktrace() {
    on_beam_stack(
        "eval_raise_preserves_class_reason_and_stacktrace",
        eval_raise_preserves_class_reason_and_stacktrace_on_stack,
    );
}

fn eval_raise_preserves_class_reason_and_stacktrace_on_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("crash");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // Pinned OTP exit/1 preserves the authored boom/0 frame, just as
    // throw/1 does. The eval completion retains that exact exception trace.
    let reply = eval(&mut sched, "boom", vec![]);
    match &outcome(reply) {
        Term::Tuple(elems) if elems.len() == 4 => {
            assert_eq!(as_atom(&elems[0]), "raise");
            assert_eq!(as_atom(&elems[1]), "exit");
            assert_eq!(as_atom(&elems[2]), "byebye");
            let Term::List {
                elements: frames,
                tail,
            } = &elems[3]
            else {
                panic!("exit/1 must retain its source stacktrace: {:?}", elems[3]);
            };
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "stacktrace must be a proper list"
            );
            let path = dir.join("eval_probe.erl");
            let file = Term::List {
                elements: path
                    .to_str()
                    .expect("fixture path UTF-8")
                    .chars()
                    .map(|ch| match u8::try_from(ch as u32) {
                        Ok(byte) => Term::SmallInteger(byte),
                        Err(_) => Term::Integer(ch as i32),
                    })
                    .collect(),
                tail: Box::new(Term::Nil),
            };
            let expected_frame = Term::Tuple(vec![
                Term::Atom(atom("eval_probe")),
                Term::Atom(atom("boom")),
                Term::SmallInteger(0),
                Term::List {
                    elements: vec![
                        Term::Tuple(vec![Term::Atom(atom("file")), file]),
                        Term::Tuple(vec![Term::Atom(atom("line")), Term::SmallInteger(4)]),
                    ],
                    tail: Box::new(Term::Nil),
                },
            ]);
            assert_eq!(
                frames.first(),
                Some(&expected_frame),
                "exit/1 must preserve the exact pinned OTP authored frame"
            );
        }
        other => panic!("expected {{raise, exit, byebye, Stack}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_throw_is_not_promoted_to_a_process_exit_error() {
    on_beam_stack(
        "eval_throw_is_not_promoted_to_a_process_exit_error",
        eval_throw_is_not_promoted_to_a_process_exit_error_on_stack,
    );
}

fn eval_throw_is_not_promoted_to_a_process_exit_error_on_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("throw");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    let reply = eval(&mut sched, "throwy", vec![]);
    match &outcome(reply) {
        Term::Tuple(elems) if elems.len() == 4 => {
            assert_eq!(as_atom(&elems[0]), "raise");
            assert_eq!(as_atom(&elems[1]), "throw");
            assert_eq!(as_atom(&elems[2]), "tossed");
            assert!(matches!(&elems[3], Term::List { elements, .. } if !elements.is_empty()));
        }
        other => panic!("expected {{raise, throw, tossed, Trace}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_of_an_unresolvable_target_routes_structured_undef() {
    on_beam_stack(
        "eval_of_an_unresolvable_target_routes_structured_undef",
        eval_of_an_unresolvable_target_routes_structured_undef_on_stack,
    );
}

fn eval_of_an_unresolvable_target_routes_structured_undef_on_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("undef");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // A function the probe does not export: `error:undef` with a stacktrace
    // naming the target, which imports classify structurally.
    let reply = eval(&mut sched, "does_not_exist", vec![]);
    match &outcome(reply) {
        Term::Tuple(elems) if elems.len() == 4 => {
            assert_eq!(as_atom(&elems[0]), "raise");
            assert_eq!(as_atom(&elems[1]), "error");
            assert_eq!(as_atom(&elems[2]), "undef");
            let Term::List {
                elements: frames, ..
            } = &elems[3]
            else {
                panic!("expected a non-empty stacktrace, got {:?}", elems[3]);
            };
            let frame = frames.first().expect("non-empty undef stacktrace");
            let Term::Tuple(mfa) = frame else {
                panic!("expected an {{M, F, Args, []}} frame, got {frame:?}");
            };
            assert_eq!(as_atom(&mfa[0]), "eval_probe");
            assert_eq!(as_atom(&mfa[1]), "does_not_exist");
        }
        other => panic!("expected {{raise, error, undef, Trace}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_timeout_kills_a_stuck_runner_and_closes_the_reply_channel() {
    on_beam_stack(
        "eval_timeout_kills_a_stuck_runner_and_closes_the_reply_channel",
        eval_timeout_kills_a_stuck_runner_and_closes_the_reply_channel_on_stack,
    );
}

fn eval_timeout_kills_a_stuck_runner_and_closes_the_reply_channel_on_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("kill");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    let handle = sched.eval_handle();
    let alias = handle.mint_alias().expect("mint live eval alias");
    let (sender, mut rx) = reply_channel();
    handle
        .try_request(
            alias.clone(),
            sender,
            atom("eval_probe"),
            atom("stuck"),
            vec![],
        )
        .expect("eval queued");

    // Drain the Eval op: the alias is registered, the runner spawns and parks in
    // its receive. No reply can arrive -- the MFA never returns.
    for _ in 0..50 {
        let _ = sched.run_one();
    }
    assert!(
        matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "a stuck eval must not have replied"
    );

    // The caller's timeout fires: cancel unregisters the alias (dropping the
    // reply sender -> the channel closes) and kills the runner.
    handle.try_cancel(alias);
    for _ in 0..50 {
        let _ = sched.run_one();
    }
    assert!(
        matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
        "cancel must drop the reply route: the channel closes with no value"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancel_racing_ahead_of_the_eval_drain_drops_silently() {
    on_beam_stack(
        "cancel_racing_ahead_of_the_eval_drain_drops_silently",
        cancel_racing_ahead_of_the_eval_drain_drops_silently_on_stack,
    );
}

fn cancel_racing_ahead_of_the_eval_drain_drops_silently_on_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("race");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // Queue the eval AND its cancel before pumping. The cancel reclaims the reply
    // sender from the pending registry (closing the channel) and queues a
    // CancelChannelAlias; when the Eval op is finally drained it finds no pending sender,
    // registers no alias, and spawns no runner. A late reply has nowhere to go --
    // it drops silently, BEAM-faithful reply-to-a-spent-alias hygiene.
    let handle = sched.eval_handle();
    let alias = handle.mint_alias().expect("mint live eval alias");
    let (sender, mut rx) = reply_channel();
    handle
        .try_request(
            alias.clone(),
            sender,
            atom("eval_probe"),
            atom("add"),
            vec![
                dreamvm_nif::EncodeSource::from_owned(1_i64),
                dreamvm_nif::EncodeSource::from_owned(2_i64),
            ],
        )
        .expect("eval queued");
    handle.try_cancel(alias);

    for _ in 0..100 {
        let _ = sched.run_one();
    }
    assert!(
        matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
        "a cancel racing ahead of the drain must close the channel with no value"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn on_beam_stack(name: &str, run: fn()) {
    let outcome = std::thread::Builder::new()
        .name(name.into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn BEAM interpreter thread")
        .join();
    if let Err(incident) = outcome {
        std::panic::resume_unwind(incident);
    }
}
