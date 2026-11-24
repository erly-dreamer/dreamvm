#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// Timer-contract delivery semantics, exercised against the erly-side reference
// substrate ([`StubSubstrate`]).
//
// The generic battery's [`run_timers`] scenario asserts the timer *contract*
// through return values (support-consistency, the OTP `cancel_timer` `false`
// read-back) so every substrate runs it. The three semantic cases the contract
// turns on -- **start fires after the deadline**, **cancel prevents delivery**,
// **cancel-after-fire reads `None`** -- need a substrate that actually hosts a
// wheel and a way to advance its clock. The real erly nodes host no wheel (they
// inherit the trait's [`TimerError::Unsupported`] default), so the stub is the
// reference: a deterministic op-log substrate whose
// [`advance_clock`](StubSubstrate::advance_clock) fires due timers without any
// wall-clock sleep (slow tests = slow code).
//
// A fired timer is asserted to arrive as an **ordinary recorded `send`** -- the
// executable form of the "no new `SubstrateEvent` variant; timers deliver
// messages" contract. `{timeout, Ref, Msg}` for a `start_timer`-shaped
// (`wrapped`) timer, the bare `Msg` for a `send_after`-shaped one.

use dreamvm_core_actor::substrate::{NodeSubstrate, TimerError};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};
use substrate_conformance::{StubSubstrate, StubSubstrateOp};

fn atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// The messages the stub recorded as delivered (fired timers land here, through
/// the same `send` path `!` uses).
fn delivered_messages(stub: &StubSubstrate) -> Vec<Term> {
    stub.ops()
        .into_iter()
        .filter_map(|op| match op {
            StubSubstrateOp::Send { message, .. } => Some(message),
            _ => None,
        })
        .collect()
}

/// A `start_timer`-shaped (wrapped) timer fires as an ordinary `{timeout, Ref,
/// Msg}` message once the clock passes its deadline -- and not a tick before.
#[test]
fn start_timer_delivers_wrapped_message_after_deadline() {
    let mut stub = StubSubstrate::new("timers@stub");
    let (owner, _) = stub.spawn_local(Default::default()).expect("spawn owner");
    let (dest, _) = stub.spawn_local(Default::default()).expect("spawn dest");

    let tref = stub
        .start_timer(owner, dest.clone(), 1_000, atom("ping"), true)
        .expect("stub arms a timer");

    // Before the deadline: nothing delivered.
    stub.advance_clock(999);
    assert!(
        delivered_messages(&stub).is_empty(),
        "a timer must not fire before its deadline"
    );

    // Crossing the deadline: exactly the wrapped {timeout, Ref, Msg}.
    stub.advance_clock(1);
    assert_eq!(
        delivered_messages(&stub),
        vec![Term::Tuple(vec![
            atom("timeout"),
            Term::Reference(tref),
            atom("ping"),
        ])],
        "a wrapped timer delivers {{timeout, Ref, Msg}} as an ordinary message"
    );
}

/// A `send_after`-shaped (unwrapped) timer fires as the bare message.
#[test]
fn send_after_delivers_bare_message() {
    let mut stub = StubSubstrate::new("timers@stub");
    let (owner, _) = stub.spawn_local(Default::default()).expect("spawn owner");
    let (dest, _) = stub.spawn_local(Default::default()).expect("spawn dest");

    stub.start_timer(owner, dest, 50, atom("bare"), false)
        .expect("stub arms a timer");
    stub.advance_clock(50);

    assert_eq!(
        delivered_messages(&stub),
        vec![atom("bare")],
        "an unwrapped timer delivers the bare message"
    );
}

/// Cancelling before the deadline prevents delivery and reports the remaining
/// time; advancing past the old deadline then delivers nothing.
#[test]
fn cancel_before_deadline_prevents_delivery() {
    let mut stub = StubSubstrate::new("timers@stub");
    let (owner, _) = stub.spawn_local(Default::default()).expect("spawn owner");
    let (dest, _) = stub.spawn_local(Default::default()).expect("spawn dest");

    let tref = stub
        .start_timer(owner.clone(), dest, 1_000, atom("ping"), true)
        .expect("stub arms a timer");

    stub.advance_clock(400);
    let remaining = stub
        .cancel_timer(owner, &tref)
        .expect("cancel is supported");
    assert_eq!(
        remaining,
        Some(600),
        "cancel returns the milliseconds left until the timer would have fired"
    );

    stub.advance_clock(1_000);
    assert!(
        delivered_messages(&stub).is_empty(),
        "a cancelled timer never fires"
    );
}

/// After a timer has fired, cancelling its ref reads `None` -- OTP
/// `cancel_timer`'s `false` for an already-expired timer -- and does not
/// re-deliver.
#[test]
fn cancel_after_fire_reads_none() {
    let mut stub = StubSubstrate::new("timers@stub");
    let (owner, _) = stub.spawn_local(Default::default()).expect("spawn owner");
    let (dest, _) = stub.spawn_local(Default::default()).expect("spawn dest");

    let tref = stub
        .start_timer(owner.clone(), dest, 10, atom("ping"), true)
        .expect("stub arms a timer");
    stub.advance_clock(10);
    assert_eq!(
        delivered_messages(&stub).len(),
        1,
        "the timer fired exactly once"
    );

    let after_fire = stub
        .cancel_timer(owner, &tref)
        .expect("cancel is supported");
    assert_eq!(
        after_fire, None,
        "cancelling an already-fired timer reads None (OTP cancel_timer false)"
    );
    // Idempotent: still exactly one delivery.
    stub.advance_clock(100);
    assert_eq!(
        delivered_messages(&stub).len(),
        1,
        "cancel-after-fire does not resurrect or re-deliver the timer"
    );
}

/// The trait's default keeps the two ops as errors-as-values on a substrate
/// with no wheel: a hand-rolled unit substrate that overrides nothing inherits
/// [`TimerError::Unsupported`] on both ops.
#[test]
fn default_impl_reports_unsupported() {
    // A minimal substrate that implements only the required ops leans on the
    // trait's timer defaults. We reuse the stub's *type* only to obtain valid
    // ids; the assertion is about the DEFAULT method bodies, so drive them via a
    // shim that does not override them.
    struct NoWheel(StubSubstrate);

    // Delegate every required op to the inner stub; deliberately do NOT override
    // start_timer / cancel_timer, so the trait defaults apply.
    impl NodeSubstrate for NoWheel {
        type Mailbox = ();
        type Error = substrate_conformance::StubError;

        fn local_pid(&mut self) -> Pid {
            self.0.local_pid()
        }
        fn local_ref(&mut self) -> erly_symbols::Ref {
            self.0.local_ref()
        }
        fn spawn_local(
            &mut self,
            o: dreamvm_core_actor::substrate::SpawnOptions,
        ) -> Result<(Pid, ()), Self::Error> {
            self.0.spawn_local(o)
        }
        fn spawn_local_named(
            &mut self,
            n: Atom,
            o: dreamvm_core_actor::substrate::SpawnOptions,
        ) -> Result<(Pid, ()), Self::Error> {
            self.0.spawn_local_named(n, o)
        }
        fn terminate_local(&mut self, p: &Pid) {
            self.0.terminate_local(p)
        }
        fn send(
            &mut self,
            t: dreamvm_core_actor::substrate::SendTarget,
            m: Term,
        ) -> Result<(), Self::Error> {
            self.0.send(t, m)
        }
        fn monitor(
            &mut self,
            f: Pid,
            t: erly_symbols::MonitorTarget,
        ) -> Result<erly_symbols::Ref, Self::Error> {
            self.0.monitor(f, t)
        }
        fn demonitor(&mut self, f: Pid, r: erly_symbols::Ref) -> Result<(), Self::Error> {
            self.0.demonitor(f, r)
        }
        fn link(
            &mut self,
            f: Pid,
            t: dreamvm_core_actor::substrate::LinkTarget,
        ) -> Result<(), Self::Error> {
            self.0.link(f, t)
        }
        fn unlink(
            &mut self,
            f: Pid,
            t: dreamvm_core_actor::substrate::LinkTarget,
        ) -> Result<(), Self::Error> {
            self.0.unlink(f, t)
        }
        fn exit(&mut self, t: Pid, r: Term) -> Result<(), Self::Error> {
            self.0.exit(t, r)
        }
        fn register(&mut self, n: Atom, p: Pid) -> Result<(), Self::Error> {
            self.0.register(n, p)
        }
        fn unregister(&mut self, n: Atom) -> Result<(), Self::Error> {
            self.0.unregister(n)
        }
        fn whereis(&self, n: &Atom) -> Option<Pid> {
            self.0.whereis(n)
        }
        fn is_process_alive(&self, p: &Pid) -> bool {
            self.0.is_process_alive(p)
        }
        fn is_local_pid(&self, p: &Pid) -> bool {
            self.0.is_local_pid(p)
        }
        fn reply_gen_call(
            &mut self,
            e: &dreamvm_core_actor::substrate::GenCallEnvelope,
            r: Term,
        ) -> Result<(), Self::Error> {
            self.0.reply_gen_call(e, r)
        }
        fn reply_spawn_request(
            &mut self,
            rr: &erly_symbols::Ref,
            req: &Pid,
            resp: dreamvm_core_actor::substrate::SpawnResponse,
        ) -> Result<(), Self::Error> {
            self.0.reply_spawn_request(rr, req, resp)
        }
        fn request_apply(
            &mut self,
            d: Pid,
            tok: u64,
            m: Atom,
            f: Atom,
            a: Vec<Term>,
        ) -> Result<(), Self::Error> {
            self.0.request_apply(d, tok, m, f, a)
        }
        // start_timer / cancel_timer: intentionally not overridden.
    }

    let mut nw = NoWheel(StubSubstrate::new("nowheel@stub"));
    let (owner, _) = nw.spawn_local(Default::default()).expect("spawn owner");
    let (dest, _) = nw.spawn_local(Default::default()).expect("spawn dest");

    assert!(
        matches!(
            nw.start_timer(owner.clone(), dest, 1, atom("x"), true),
            Err(TimerError::Unsupported)
        ),
        "a substrate with no wheel inherits start_timer -> Unsupported"
    );
    let r = nw.local_ref();
    assert!(
        matches!(nw.cancel_timer(owner, &r), Err(TimerError::Unsupported)),
        "a substrate with no wheel inherits cancel_timer -> Unsupported"
    );
}
