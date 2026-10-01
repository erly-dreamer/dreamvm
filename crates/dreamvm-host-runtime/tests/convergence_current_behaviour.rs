//! What a LIVE native process observes when it applies BEAM code today.
//!
//! This is the DREAM-side half of the R1 "freeze semantic fixtures" package in
//! `docs/plans/rust-beam-process-convergence.md`. The pinned-OTP half
//! (`crates/dreamvm/tests/convergence_semantics_diff.rs`) states the contract:
//! an apply is a call in the applying process, so identity, mailbox,
//! dictionary and exception edge are all that process's. This file records
//! what DREAM does instead, so the mismatch is visible, pinned, and impossible
//! to close silently.
//!
//! **Every assertion here is CURRENT behaviour, not the selected endpoint.**
//! ADR 0045 selects same-pid execution; DREAM routes a native apply through
//! `spawn_apply_trampoline`, a real transient BEAM process with its own pid,
//! mailbox and dictionary. A test asserting the endpoint would be red for the
//! wrong reason and would have to be rewritten when convergence lands. These
//! assert the helper's observable signature and name the endpoint in each doc
//! comment, so when a package makes an apply same-pid the affected test fails
//! and is rewritten deliberately.
//!
//! The fiber is the home used throughout because it is the only native process
//! home with ANY process-owned apply verb today (`Fiber::eval*` ->
//! `Desire::Eval`). Async and OS-thread contexts have no apply at all and must
//! borrow an off-VM `Node`; that gap is recorded in
//! `convergence_cross_home_shapes.rs`.

#![cfg(feature = "beam")]

mod common;

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_messaging::Delivery;
use dreamvm_nif::OwnedTerm;
use dreamvm_sched::Scheduler;
use dreamvm_term::Pid as DreamPid;
use erly_symbols::Atom;

const NODE: &str = "dream@127.0.0.1";
const EVAL_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound on any cross-thread handoff in these tests. Generous: a failure here
/// must mean "the fiber never answered", not "the box was busy".
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn semantic_debug(value: OwnedTerm) -> String {
    format!(
        "{:?}",
        dreamvm_etf::owned_to_etf(value).expect("project fixture value")
    )
}

fn eval_error_debug(error: dreamvm_fiber::EvalError) -> String {
    match error {
        dreamvm_fiber::EvalError::Raised {
            class,
            reason,
            stacktrace,
        } => format!(
            "Raised {{ class: {class:?}, reason: {}, stacktrace: {} }}",
            semantic_debug(reason),
            semantic_debug(stacktrace),
        ),
        other => format!("{other:?}"),
    }
}

fn install(sched: &mut Scheduler, fixture: &str) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture);
    install_bytes(sched, bytes);
}

fn install_bytes(sched: &mut Scheduler, bytes: &[u8]) {
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse convergence fixture");
    let lowered: DreamModule = lower(&repr, &BifTable::new()).expect("lower convergence fixture");
    let activated = sched
        .activate_portable_module(Arc::new(lowered))
        .expect("activate convergence fixture through the canonical module owner");
    sched.register_module(activated);
}

/// A VM with the convergence fixtures loaded. The same committed `.beam` bytes
/// back the pinned-OTP differential, so the two halves cannot drift apart.
fn booted_vm() -> SchedulerRuntime {
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    install(&mut sched, "convergence_apply_identity");
    install(&mut sched, "convergence_apply_mailbox");
    install(&mut sched, "convergence_apply_pdict");
    install(&mut sched, "convergence_mixed_target");
    // collect/1 calls the real OTP lists:sum/1 and lists:seq/2 exports.
    install_bytes(
        &mut sched,
        dreamvm_test_fixtures::otp_fixture_bytes("lists").expect("pinned OTP lists fixture"),
    );
    SchedulerRuntime::spawn(sched).expect("scheduler runtime starts")
}

/// SELECTED ENDPOINT (ADR 0045): `self_pid()` and the BEAM `self()` observed by
/// an applied target are the same pid.
///
/// CURRENT: they differ. `Desire::Eval` reaches `spawn_apply_trampoline`, which
/// spawns a parentless transient BEAM process (`SpawnOpts::default()`), runs
/// the target there, and routes the result back through that runner's exit. So
/// the target's `self()` is a pid that is already dead by the time the fiber
/// resumes.
#[test]
fn fiber_eval_target_reports_the_transient_helpers_pid_not_the_fibers() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let native_pid = fiber.self_pid();
            let applied_pid: DreamPid = fiber
                .eval(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("apply target_self/0");
            tx.send((native_pid, applied_pid))
                .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn fiber");

    let (native_pid, applied_pid) = rx
        .recv_timeout(REPLY_TIMEOUT)
        .expect("fiber reports both pids");
    assert_ne!(
        native_pid, applied_pid,
        "A native apply now runs as the applying process. That is the ADR 0045 \
         endpoint: rewrite this test to assert equality, move the plan's \
         \"Applying identity\" evidence row, and check the helper-admission \
         counter is zero."
    );
}

/// SELECTED ENDPOINT: process-local state is retained across an apply, because
/// the applied code runs in the applying process.
///
/// CURRENT: each apply gets a fresh transient process with an empty dictionary,
/// so a write in one apply is invisible to the next and to the fiber.
#[test]
fn fiber_eval_does_not_retain_process_dictionary_across_applies() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let write: OwnedTerm = fiber
                .eval_terms(
                    "convergence_apply_pdict",
                    "write",
                    vec![
                        OwnedTerm::portable_atom(atom("shared")),
                        OwnedTerm::portable_atom(atom("written_by_the_first_apply")),
                    ],
                    EVAL_TIMEOUT,
                )
                .expect("apply write/2");
            let read: OwnedTerm = fiber
                .eval_terms(
                    "convergence_apply_pdict",
                    "read",
                    vec![OwnedTerm::portable_atom(atom("shared"))],
                    EVAL_TIMEOUT,
                )
                .expect("apply read/1");
            tx.send((semantic_debug(write), semantic_debug(read)))
                .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn fiber");

    let (write, read) = rx
        .recv_timeout(REPLY_TIMEOUT)
        .expect("fiber reports both dictionary results");
    assert!(
        write.contains("undefined"),
        "the first apply's put/2 should report no previous value, got {write}"
    );
    assert!(
        read.contains("undefined"),
        "A second apply now reads the first apply's dictionary write. That is \
         the ADR 0045 endpoint: rewrite this test to assert retention and move \
         the plan's \"Dictionary and flags\" evidence row. Got {read}"
    );
}

/// SELECTED ENDPOINT: one ordered mailbox. A message already queued for the
/// native process is consumable by the applied target, and a self-send inside
/// the target is the process's next eligible message.
///
/// CURRENT: two queues. The applied target receives from the transient
/// helper's own empty mailbox, and its self-send lands in the helper's mailbox
/// and dies with it.
#[test]
fn fiber_eval_target_sees_a_separate_mailbox_in_both_directions() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    let handle = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            // Synchronise on the test's sentinel first, so the queue is
            // provably reachable before anything is asserted about it.
            match fiber.recv::<i64>() {
                Delivery::Info(7) => {}
                other => panic!("unexpected sentinel delivery: {other:?}"),
            }

            // Put a message the applied target is looking for into the FIBER's
            // queue, and leave it there.
            let own_pid = fiber.self_pid();
            fiber
                .send(own_pid, (atom("pre"), 1_i64))
                .expect("queue {pre, 1} on the fiber itself");

            // Direction 1: the applied target looks for {pre, V}. Under one
            // mailbox it finds the message queued above.
            let taken: OwnedTerm = fiber
                .eval_terms(
                    "convergence_apply_mailbox",
                    "take",
                    vec![OwnedTerm::portable_atom(atom("pre"))],
                    EVAL_TIMEOUT,
                )
                .expect("apply take/1");

            // The message is still in the fiber's queue afterwards, which is
            // what proves the row above is about a mailbox SPLIT rather than
            // about the message never having arrived.
            let still_queued = match fiber.try_recv::<(Atom, i64)>() {
                Some(Delivery::Info((tag, value))) => {
                    assert_eq!(tag, atom("pre"));
                    assert_eq!(value, 1);
                    true
                }
                None => false,
                other => panic!("unexpected retained mailbox delivery: {other:?}"),
            };

            // Direction 2: the target self-sends, then the fiber looks. The
            // queue is empty at this point, so anything found came from the
            // applied target.
            let _: OwnedTerm = fiber
                .eval_terms(
                    "convergence_apply_mailbox",
                    "post_send",
                    vec![],
                    EVAL_TIMEOUT,
                )
                .expect("apply post_send/0");
            let after_self_send = fiber.try_recv::<(Atom, i64)>().is_some();

            // And what the target thinks the queue length is.
            let queue_len: i64 = fiber
                .eval(
                    "convergence_apply_mailbox",
                    "queue_len",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("apply queue_len/0");

            tx.send((
                semantic_debug(taken),
                still_queued,
                after_self_send,
                queue_len,
            ))
            .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn fiber");

    handle.send_blocking(7_i64).expect("queue the sentinel");
    let (taken, still_queued, after_self_send, queue_len) = rx
        .recv_timeout(REPLY_TIMEOUT)
        .expect("fiber reports both mailbox directions");

    assert!(
        still_queued,
        "the queued message must still be in the fiber's own queue after the \
         apply, or this test is not measuring a mailbox split"
    );
    assert!(
        taken.contains("empty"),
        "An applied target now consumes the native process's queued message. \
         That is the ADR 0045 endpoint: rewrite this test and move the plan's \
         \"Mailbox Rust to BEAM\" evidence row. Got {taken}"
    );
    assert!(
        !after_self_send,
        "An applied target's self-send now reaches the native process. That is \
         the ADR 0045 endpoint: rewrite this test and move the plan's \
         \"Mailbox BEAM to Rust\" evidence row."
    );
    assert_eq!(
        queue_len, 0,
        "`message_queue_len` read inside an apply now reports the native \
         process's queue instead of the helper's. That is the ADR 0045 \
         endpoint for the observability row."
    );
}

/// SELECTED ENDPOINT: a raise in an applied target unwinds the APPLYING
/// process's stack, so the caller's own frame appears in the stacktrace (the
/// `caller_frame_present` row of the pinned-OTP exception fixture).
///
/// CURRENT: the exception is a transient helper's terminal, forwarded to the
/// fiber as a typed `EvalError::Raised` value. Class and reason survive; the
/// fiber's stack was never unwound, and the fiber stays alive either way.
#[test]
fn fiber_eval_forwards_a_raise_as_a_value_without_unwinding_the_fiber() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let raised = fiber
                .eval_terms(
                    "convergence_apply_identity",
                    "no_such_function_at_all",
                    vec![OwnedTerm::portable_atom(atom("original_argument"))],
                    EVAL_TIMEOUT,
                )
                .err()
                .map(|error| {
                    if let dreamvm_fiber::EvalError::Raised {
                        class,
                        reason,
                        stacktrace,
                    } = error
                    {
                        assert_eq!(class, dreamvm_error::Class::Error);
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(reason).expect("project undef reason"),
                            erly_etf::Term::Atom(atom("undef")),
                        );
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(stacktrace).expect("project undef stack"),
                            erly_etf::Term::List {
                                elements: vec![erly_etf::Term::Tuple(vec![
                                    erly_etf::Term::Atom(atom("convergence_apply_identity")),
                                    erly_etf::Term::Atom(atom("no_such_function_at_all")),
                                    erly_etf::Term::List {
                                        elements: vec![erly_etf::Term::Atom(atom(
                                            "original_argument"
                                        ))],
                                        tail: Box::new(erly_etf::Term::Nil),
                                    },
                                    erly_etf::Term::Nil,
                                ])],
                                tail: Box::new(erly_etf::Term::Nil),
                            },
                        );
                        "Raised undef with the requested MFA and arguments".to_owned()
                    } else {
                        eval_error_debug(error)
                    }
                })
                .unwrap_or_else(|| "unexpectedly returned a value".to_owned());

            // The decisive part: the fiber is still running afterwards and can
            // complete an ordinary apply. A same-process raise would have
            // unwound it.
            let survived: i64 = fiber
                .eval(
                    "convergence_mixed_target",
                    "sum_to",
                    &[1000_i64],
                    EVAL_TIMEOUT,
                )
                .expect("apply sum_to/1 after the raise");

            tx.send((raised, survived))
                .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn fiber");

    let (raised, survived) = rx
        .recv_timeout(REPLY_TIMEOUT)
        .expect("fiber reports the raise outcome");
    assert!(
        raised.contains("Raised"),
        "an undefined apply target must surface as a raised BEAM exception, got {raised}"
    );
    assert_eq!(
        survived, 500_500,
        "the fiber must stay usable after an applied target raised"
    );
}

// ===========================================================================
// R1 item 5: the four labeled controls.
//
// The plan is explicit that these must be labeled by SEMANTICS and must never
// be collapsed into one speed ranking. So each control asserts its own
// IDENTITY signature rather than a duration: what process the work runs as is
// the property that makes the four incomparable, and it is also the property
// convergence changes. A later performance packet times exactly these four;
// this test is what stops it from timing four things that do not mean the same.
// ===========================================================================

/// Control 1: CURRENT ISOLATED HELPER (`Fiber::eval` -> `spawn_apply_trampoline`).
///
/// Semantics: real BEAM execution in a fresh transient process with its own
/// pid, mailbox, dictionary, links and exit. Crash-isolated from the caller,
/// killable on timeout. ADR 0045 keeps this as an EXPLICIT isolated-eval
/// operation after convergence; it stops being the implicit route for an
/// ordinary import.
///
/// Control 2: REAL SERVED-PROCESS CALL (`convergence_mixed_target:stamp/1`).
///
/// Semantics: the independent-process protocol. A long-lived server answers
/// over its mailbox; the answer carries the SERVER's identity, and the cost
/// includes send, receive, and scheduling of two processes. This control must
/// stay distinct from the same-pid rows forever: converged apply is not
/// supposed to make a served call cheaper, and a benchmark that ranks them
/// together is measuring the wrong thing.
///
/// Control 3: PURE-BEAM LOCAL CALL
/// (`convergence_apply_identity:same_pid_through_apply/0`).
///
/// Semantics: the same-process semantic control. This is what a converged
/// process-owned apply must become indistinguishable from.
///
/// Control 4: CLOSEST PURE-RUST COMPUTATION.
///
/// Semantics: no BEAM process, no term conversion, no scheduling. The floor
/// for the conversion-and-dispatch context, not a target: a converged apply
/// that reached it would have stopped running BEAM semantics.
#[test]
fn the_four_labeled_controls_have_distinct_identity_signatures() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let caller = fiber.self_pid();

            // Control 1: isolated helper. Runs BEAM, different pid.
            let isolated_pid: DreamPid = fiber
                .eval(
                    "convergence_apply_identity",
                    "target_self",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("isolated-helper control");

            // Control 2: real served-process call. Runs BEAM in a THIRD
            // process, reached over a mailbox protocol, and reports that
            // server's identity.
            let served: (Atom, DreamPid) = fiber
                .eval(
                    "convergence_mixed_target",
                    "stamp",
                    &[atom("payload")],
                    EVAL_TIMEOUT,
                )
                .expect("the served control answers {Payload, ServerPid}");

            // Control 3: pure-BEAM local call. One process from the BEAM
            // side's own point of view: a dynamic apply, a local fun and an
            // external fun inside the target all run as the target itself. The
            // same export is a row of the pinned-OTP fixture, so this control
            // and the contract are the same committed bytes.
            let pure_beam_same_pid: bool = fiber
                .eval(
                    "convergence_apply_identity",
                    "same_pid_through_apply",
                    &[] as &[i64],
                    EVAL_TIMEOUT,
                )
                .expect("pure-BEAM control");

            // Control 4: closest pure-Rust computation. Same arithmetic as
            // `convergence_mixed_target:sum_to/1`, no VM involved.
            let pure_rust: i64 = (1..=1000_i64).sum();
            let via_beam: i64 = fiber
                .eval(
                    "convergence_mixed_target",
                    "sum_to",
                    &[1000_i64],
                    EVAL_TIMEOUT,
                )
                .expect("pure-BEAM arithmetic control");

            tx.send((
                caller,
                isolated_pid,
                format!("{:?}", served.0),
                served.1,
                pure_beam_same_pid,
                pure_rust,
                via_beam,
            ))
            .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn fiber");

    let (caller, isolated_pid, served_payload, served_pid, pure_beam_same_pid, pure_rust, via_beam) =
        rx.recv_timeout(REPLY_TIMEOUT)
            .expect("fiber reports every control");

    // Control 1 is a DIFFERENT process from the caller. When convergence lands
    // this stays true only because explicit isolated eval is retained.
    assert_ne!(
        caller, isolated_pid,
        "the isolated-helper control must run in its own process; if it does \
         not, it is no longer a control for isolated eval"
    );
    // Control 2 answers with a third process's identity and the echoed
    // payload, over a real mailbox round trip. It is a different process from
    // BOTH the caller and the isolated helper, which is what makes it the
    // independent-process protocol control rather than another apply.
    assert!(
        served_payload.contains("payload"),
        "the served-process control must echo its payload, got {served_payload}"
    );
    assert_ne!(
        served_pid, caller,
        "the served-process control must answer from its own process"
    );
    assert_ne!(
        served_pid, isolated_pid,
        "the served-process control must be a different process from the \
         isolated helper that called it"
    );
    // Control 3 is the same-process semantic control the endpoint targets.
    assert!(
        pure_beam_same_pid,
        "the pure-BEAM control must observe caller and target sharing one pid"
    );
    // Control 4 computes the same value with no process at all, which is why
    // it is a context floor rather than a target.
    assert_eq!(
        pure_rust, via_beam,
        "the pure-Rust control must compute the same value as the BEAM target, \
         or it is not a control for the same work"
    );
}

/// R1 item 3: the application-shaped mixed Rust loop.
///
/// A native process drives a real sequence of BEAM work rather than one leaf
/// call: allocation-and-collection (`collect/1`), a preemptible loop
/// (`work/1`), and a target that SUSPENDS in a receive (`recv_then_reply/1`).
/// The yielding and receiving targets are the ones that matter, because a
/// converged apply has to keep the native parent parked across exactly those
/// transitions; an apply that only ever runs a leaf function proves nothing.
///
/// CURRENT: every iteration is a separate transient helper, so the loop also
/// records that a native process pays one process admission per call. The
/// values are asserted against the pinned-OTP fixture's own committed results.
#[test]
fn an_application_shaped_native_loop_drives_yielding_and_receiving_targets() {
    let vm = booted_vm();
    let (tx, rx) = channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let mut collected = Vec::new();
            let mut helper_pids = Vec::new();

            for _ in 0..4 {
                // Allocating + collecting work.
                let sum: i64 = fiber
                    .eval(
                        "convergence_mixed_target",
                        "collect",
                        &[8_i64],
                        EVAL_TIMEOUT,
                    )
                    .unwrap_or_else(|error| panic!("apply collect/1: {}", eval_error_debug(error)));
                // Preemptible work: long enough to be rescheduled at least
                // once under any realistic reduction budget.
                let work: i64 = fiber
                    .eval("convergence_mixed_target", "work", &[5_i64], EVAL_TIMEOUT)
                    .expect("apply work/1");
                // A target that yields voluntarily and reports its identity.
                let yielded: DreamPid = fiber
                    .eval(
                        "convergence_mixed_target",
                        "yield_then_self",
                        &[] as &[i64],
                        EVAL_TIMEOUT,
                    )
                    .expect("apply yield_then_self/0");
                collected.push((sum, work));
                helper_pids.push(yielded);
            }

            // A target that SUSPENDS in a receive. It times out rather than
            // being answered, because nothing can reach the transient helper's
            // mailbox to answer it: the ping would have to be addressed to a
            // pid that only exists for the duration of this call. That is the
            // structural consequence the endpoint removes.
            let receiving: OwnedTerm = fiber
                .eval_terms(
                    "convergence_mixed_target",
                    "recv_then_reply",
                    vec![
                        OwnedTerm::portable_small(50).expect("fixture timeout is a small integer"),
                    ],
                    EVAL_TIMEOUT,
                )
                .expect("apply recv_then_reply/1");

            tx.send((collected, helper_pids, semantic_debug(receiving)))
                .expect("test receiver remains alive");
            Ok(())
        }))
        .expect("spawn fiber");

    let (collected, helper_pids, receiving) = rx
        .recv_timeout(REPLY_TIMEOUT)
        .expect("native loop reports its results");

    // The values match the pinned-OTP fixture's committed run/0 results, so a
    // drift in either half fails one of the two tests.
    assert_eq!(
        collected,
        vec![(204_i64, 2_502_500_i64); 4],
        "the mixed loop's BEAM results must match convergence_mixed_target:run/0"
    );
    assert!(
        receiving.contains("timeout"),
        "the receiving target times out today because nothing can address the \
         transient helper's mailbox, got {receiving}"
    );

    // CURRENT: every iteration admitted its own process. When process-owned
    // apply lands this becomes a single repeated pid (the fiber's own), which
    // is precisely the plan's "zero helper admission" counter assertion.
    // Compare by rendered identity: a pid is not a valid set key (it carries a
    // node atom with interior mutability), and the rendering is exact here.
    let unique: std::collections::BTreeSet<String> =
        helper_pids.iter().map(|pid| format!("{pid:?}")).collect();
    assert_eq!(
        unique.len(),
        helper_pids.len(),
        "Applies now reuse one process identity. That is the ADR 0045 \
         endpoint: rewrite this assertion to require ONE pid equal to the \
         fiber's own, and check helper admission counts zero."
    );
}
