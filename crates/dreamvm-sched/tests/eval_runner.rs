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
//! - `eval_probe:add(7, 35)` -> `{return, 42}`
//! - `eval_probe:boom()` -> `{raise, exit, byebye, []}`
//! - an unresolvable target -> `{raise, error, undef, [{M,F,Args,[]}]}`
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
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::CompletionSender;
use dreamvm_sched::Scheduler;
use dreamvm_term::{ReprView, Term};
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

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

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

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("eval_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module));
    sched
}

fn atom(name: &str) -> Atom {
    name.parse::<Atom>().expect("valid atom")
}

/// Build a `CompletionSender` that forwards the eval reply term down a one-shot,
/// the shape a real `Node` uses to bridge the channel alias to an off-VM caller.
fn reply_channel() -> (
    CompletionSender,
    oneshot::Receiver<dreamvm_term::OffHeapTerm>,
) {
    let (tx, rx) = oneshot::channel::<dreamvm_term::OffHeapTerm>();
    let sender = CompletionSender::new(move |term| {
        let _ = tx.send(term);
    });
    (sender, rx)
}

/// Pump the scheduler until the eval reply arrives on `rx`.
fn pump_until_term(
    sched: &mut Scheduler,
    mut rx: oneshot::Receiver<dreamvm_term::OffHeapTerm>,
) -> Term {
    for _ in 0..10_000 {
        let _ = sched.run_one();
        match rx.try_recv() {
            Ok(term) => return term.into_term(),
            Err(oneshot::error::TryRecvError::Empty) => continue,
            Err(oneshot::error::TryRecvError::Closed) => {
                panic!("eval reply channel closed with no value")
            }
        }
    }
    panic!("eval did not resolve within the slot budget");
}

/// Run `eval_probe:function(args)` through the eval handle and pump until the
/// `{Ref, Outcome}` reply arrives.
fn eval(sched: &mut Scheduler, function: &str, args: Vec<Term>) -> Term {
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
                .map(|term| dreamvm_term::OffHeapTerm::detach(&term))
                .collect(),
        )
        .expect("eval queued");
    pump_until_term(sched, rx)
}

/// The `Outcome` half of a `{Ref, Outcome}` eval reply (asserting the reply IS a
/// tagged 2-tuple whose first element is the alias ref).
fn outcome(reply: &Term) -> Term {
    match reply.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            assert!(
                matches!(elems[0].view(), ReprView::Ref(_)),
                "eval reply must be {{Ref, Outcome}}; got a non-ref tag {:?}",
                elems[0]
            );
            elems[1].clone()
        }
        other => panic!("eval reply must be a 2-tuple {{Ref, Outcome}}, got {other:?}"),
    }
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected an integer, got {other:?}"),
    }
}

fn as_atom(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("expected an atom, got {other:?}"),
    }
}

#[test]
fn eval_of_a_real_mfa_routes_the_value_through_the_alias() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("value");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // add(7, 35) == 42, evaluated on a fresh BEAM-visible runner off-VM.
    let reply = eval(&mut sched, "add", vec![Term::int(7), Term::int(35)]);
    let wire = outcome(&reply);
    let ReprView::Tuple(parts) = wire.view() else {
        panic!("expected {{return, 42}}, got {wire:?}");
    };
    assert_eq!(as_atom(&parts[0]), "return");
    assert_eq!(as_int(&parts[1]), 42, "eval of add/2 must return 42");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_raise_preserves_class_reason_and_stacktrace() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("crash");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // `exit(byebye)` keeps its exception class and raw reason. Exit-class
    // exceptions carry an empty stacktrace here.
    let reply = eval(&mut sched, "boom", vec![]);
    match outcome(&reply).view() {
        ReprView::Tuple(elems) if elems.len() == 4 => {
            assert_eq!(as_atom(&elems[0]), "raise");
            assert_eq!(as_atom(&elems[1]), "exit");
            assert_eq!(as_atom(&elems[2]), "byebye");
            assert!(matches!(elems[3].view(), ReprView::Nil));
        }
        other => panic!("expected {{raise, exit, byebye, []}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_throw_is_not_promoted_to_a_process_exit_error() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("throw");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    let reply = eval(&mut sched, "throwy", vec![]);
    match outcome(&reply).view() {
        ReprView::Tuple(elems) if elems.len() == 4 => {
            assert_eq!(as_atom(&elems[0]), "raise");
            assert_eq!(as_atom(&elems[1]), "throw");
            assert_eq!(as_atom(&elems[2]), "tossed");
            assert!(matches!(elems[3].view(), ReprView::Cons(..)));
        }
        other => panic!("expected {{raise, throw, tossed, Trace}}, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_of_an_unresolvable_target_routes_structured_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("undef");
    let mut sched = scheduler_with_probe(&dir, &erlc);

    // A function the probe does not export: `error:undef` with a stacktrace
    // naming the target, which imports classify structurally.
    let reply = eval(&mut sched, "does_not_exist", vec![]);
    match outcome(&reply).view() {
        ReprView::Tuple(elems) if elems.len() == 4 => {
            assert_eq!(as_atom(&elems[0]), "raise");
            assert_eq!(as_atom(&elems[1]), "error");
            assert_eq!(as_atom(&elems[2]), "undef");
            let ReprView::Cons(frame, _) = elems[3].view() else {
                panic!("expected a non-empty stacktrace, got {:?}", elems[3]);
            };
            let ReprView::Tuple(mfa) = frame.view() else {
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
                dreamvm_term::OffHeapTerm::detach(&Term::int(1)),
                dreamvm_term::OffHeapTerm::detach(&Term::int(2)),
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
