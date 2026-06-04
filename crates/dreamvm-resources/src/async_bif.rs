//! Asynchronous-BIF trap-and-resume registry (K1).
//!
//! # What this is
//!
//! The substrate for the BIF trapping convention: when a BEAM process calls a
//! blocking I/O BIF (`gen_tcp:accept/1`, `gen_tcp:recv/2,3`, `gen_tcp:send/2`,
//! and the `ssl:*` equivalents), the BIF must NOT block the scheduler thread
//! (the v0.4 `Handle::block_on` stance wedges the entire single-scheduler VM --
//! the first scheduled Thousand-Island acceptor looping `gen_tcp:accept` at
//! `infinity` would freeze every other process forever). Instead the BIF
//! *traps*: it spawns a tokio task to drive the async operation, registers the
//! result channel here, and signals the interpreter to park the calling process.
//! When the task completes, the scheduler drains the result, places it in the
//! parked process's `X[0]`, and unparks it (the A4/A7 resume substrate).
//!
//! This is DREAM's analogue of OTP's `ERTS_BIF_YIELD` / trap convention
//! (`erts/emulator/beam/bif.h`): a BIF that cannot complete in one slice sets up
//! a continuation and `goto context_switch`es; the scheduler reschedules the
//! process when the work is ready. DREAM does not replicate C BEAM's exact
//! continuation-frame machinery -- the *model* (yield, park, resume with a
//! result) is what holds.
//!
//! # Why it lives here (layer placement)
//!
//! The trap has two ends in different layers, exactly mirroring
//! [`crate::socket_delivery`]:
//!
//! - The **producer** is a tokio task spawned by the blocking BIF body
//!   (`dreamvm-bif-inet` layer 6 / `dreamvm-bif-ssl` layer 7), where the socket
//!   future is owned. It drives the future to a [`TrapResult`] and pushes it
//!   onto a channel.
//! - The **consumer** is the scheduler's `run_one` (layer 7), which drains the
//!   channel each slot, writes the result into the parked caller's `X[0]`, and
//!   unparks it.
//!
//! Neither end may depend on the other (`dreamvm-bif-inet` cannot depend on
//! `dreamvm-sched`; the scheduler must not pull `tokio-rustls` via
//! `dreamvm-bif-ssl`). `dreamvm-resources` (layer 5) is the lowest crate both
//! already depend on, and holds [`crate::socket_delivery`] for the identical
//! reason. The trap registry is the layer-correct shared home.
//!
//! # Sans-IO
//!
//! This module stays within the layer-5 sans-IO constraint (ADR 0002): it holds
//! a `std::sync::mpsc::Receiver` and a thread-local trap-intent cell. No tokio,
//! no `.await`. The tokio task that drives the future and feeds the channel
//! lives in the BIF crate; the `std::sync::mpsc::Sender` it holds is `Send` and
//! works unchanged inside a spawned task.
//!
//! # The trap-intent thread-local
//!
//! The pure BIF dispatch surface is `fn(&[Term]) -> Result<Term, Exception>`
//! (`dreamvm-bif-erlang::BifFn`); it has no third channel to say "I trapped".
//! Rather than churn that signature across every BIF crate, a trapping BIF calls
//! [`set_pending_trap`] inside its body (after spawning the driver task and
//! [`arm`]ing the result channel) and returns a placeholder value. The
//! interpreter calls [`take_pending_trap`] immediately after each synchronous
//! BIF dispatch; a set flag means the placeholder must be discarded and the
//! process parked via `InterpError::Trapped`.
//!
//! This is sound because the v0.5 scheduler is single-threaded: the BIF body and
//! the interpreter's post-dispatch check run on the same thread with nothing
//! interleaved between them. The thread-local is the cheapest correct carrier;
//! when true multi-scheduler execution lands (v0.6), each scheduler thread has
//! its own cell, which remains correct (a BIF runs to its trap point on exactly
//! one scheduler thread).

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;

use dreamvm_term::{Pid, Term};

/// The resolved outcome of a trapped BIF: the term to place in the resumed
/// process's `X[0]`.
///
/// A trapped BIF always resolves to a normal Erlang term. Blocking socket BIFs
/// follow OTP's `{ok, Value} | {error, Reason}` convention, so success and
/// failure are both ordinary terms -- the async path never needs to raise an
/// Erlang exception. (A BIF that must raise does so *synchronously*, before
/// trapping: it returns `Err(exc)` from `BifTable::dispatch` and never sets the
/// trap-intent flag.) Keeping the resume value a plain `Term` means the
/// scheduler resumes a parked process by a single `X[0]` write, with no
/// exception-injection path -- the simplest mechanism that is also correct for
/// every blocking BIF DREAM ships.
pub type TrapResult = Term;

/// A pending trap: the channel the driver task pushes its single result onto.
struct PendingTrap {
    /// Receiver end of the one-shot-style channel from the driver task.
    rx: Receiver<TrapResult>,
}

/// A completed trap ready for the scheduler to resume.
pub struct CompletedTrap {
    /// The process that trapped and must be resumed.
    pub owner: Pid,
    /// The term to place in the resumed process's `X[0]`.
    pub result: TrapResult,
}

/// The `{error, closed}` term produced when a trap's driver task disconnects
/// without sending a result (it panicked or was dropped). Built without an atom
/// interner -- `erly_symbols::Atom` is content-addressed -- so the registry
/// stays free of an atom-table dependency, matching the rest of layer 5.
fn error_closed_term() -> Term {
    let atom = |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom"));
    Term(dreamvm_term::Repr::Tuple(vec![
        atom(b"error"),
        atom(b"closed"),
    ]))
}

/// Process-global registry of in-flight traps, keyed by the trapped process pid.
///
/// A process can have at most one in-flight trap at a time: a BEAM process is
/// strictly sequential, so when it traps on a blocking BIF it is parked and runs
/// no further code (and thus issues no further trap) until resumed. Keying by
/// pid is therefore exact.
struct Registry {
    pending: HashMap<Pid, PendingTrap>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(Registry {
            pending: HashMap::new(),
        })
    })
}

thread_local! {
    /// Set by a trapping BIF body (via [`set_pending_trap`]) to tell the
    /// interpreter the just-dispatched BIF parked the process instead of
    /// producing a value. Cleared by [`take_pending_trap`].
    static PENDING_TRAP: Cell<bool> = const { Cell::new(false) };

    /// The pid of the process the scheduler is currently driving. Set by the
    /// scheduler around each slot's dispatch via [`set_current_pid`]; read by a
    /// trapping BIF body via [`current_pid`] so it can [`arm`] its trap under the
    /// correct owner. `None` outside a scheduler slot (pure-BIF unit tests, HO
    /// BIFs invoked off a slot). Sound for the same single-threaded reason as
    /// the trap-intent flag.
    static CURRENT_PID: RefCell<Option<Pid>> = const { RefCell::new(None) };
}

/// Record the pid of the process about to run a scheduler slot. The scheduler
/// calls this immediately before driving the process and [`clear_current_pid`]
/// immediately after, so a trapping BIF body can recover its own pid.
pub fn set_current_pid(pid: Pid) {
    CURRENT_PID.with(|c| *c.borrow_mut() = Some(pid));
}

/// Clear the current-process pid after a scheduler slot ends.
pub fn clear_current_pid() {
    CURRENT_PID.with(|c| *c.borrow_mut() = None);
}

/// The pid of the process currently running on this scheduler thread, if any.
/// A trapping BIF reads this to [`arm`] its trap under the right owner.
pub fn current_pid() -> Option<Pid> {
    CURRENT_PID.with(|c| c.borrow().clone())
}

/// The pid of the process whose socket resources are being attributed.
///
/// Renamed surface for [`current_pid`] with a narrowed scope: **MUST NOT be
/// used for trap arming** (that is the role of [`current_pid`] / [`arm`]; this
/// surface is purely for recording socket-handle ownership at construction time,
/// e.g. `tcp.rs:340` and `tls.rs:419`). The thread-local stays; the name
/// communicates intent.
///
/// The `CURRENT_PID` thread-local and the full `arm` / `drain` / `cancel` path
/// will be cleaned up in chunk 6 of the trap-state-on-process refactor (#4).
pub fn owning_pid_attribution() -> Option<Pid> {
    CURRENT_PID.with(|c| c.borrow().clone())
}

/// Register an in-flight trap for `owner`, attaching the result channel the
/// driver task will push onto.
///
/// Called by a blocking BIF body after it has spawned the tokio task that drives
/// the async operation. A pre-existing entry for the same pid is replaced (it
/// cannot legitimately occur -- a parked process issues no new BIF call -- so a
/// replacement indicates a stale entry from a prior, abandoned trap and dropping
/// it is the safe choice).
pub fn arm(owner: Pid, rx: Receiver<TrapResult>) {
    tracing::trace!(
        target: "dreamvm_resources::trap",
        owner = ?owner,
        "trap_arm",
    );
    let mut reg = registry().lock().expect("async-bif registry poisoned");
    reg.pending.insert(owner, PendingTrap { rx });
}

/// Drain every trap whose driver task has completed, returning the resumable
/// outcomes. Non-blocking: a trap whose task is still running is left in place.
///
/// Called once per scheduler slot, alongside [`crate::socket_delivery::drain`].
/// A completed entry is removed from the registry; an entry whose channel is
/// still empty (task in flight) is retained. A channel that disconnected without
/// sending (the driver task panicked or was dropped before sending) is also
/// removed -- its process would otherwise be parked forever; it is resumed with
/// a `badarg` so it observes a defined failure rather than wedging.
pub fn drain() -> Vec<CompletedTrap> {
    use std::sync::mpsc::TryRecvError;

    let mut out = Vec::new();
    let mut reg = registry().lock().expect("async-bif registry poisoned");
    let mut done: Vec<Pid> = Vec::new();

    if !reg.pending.is_empty() {
        tracing::trace!(
            target: "dreamvm_resources::trap",
            pending = reg.pending.len(),
            "trap_drain_pending",
        );
    }

    for (owner, trap) in reg.pending.iter() {
        match trap.rx.try_recv() {
            Ok(result) => {
                tracing::trace!(
                    target: "dreamvm_resources::trap",
                    owner = ?owner,
                    "trap_drain_ok",
                );
                out.push(CompletedTrap {
                    owner: owner.clone(),
                    result,
                });
                done.push(owner.clone());
            }
            Err(TryRecvError::Empty) => {
                // Driver task still running; leave the process parked.
            }
            Err(TryRecvError::Disconnected) => {
                tracing::trace!(
                    target: "dreamvm_resources::trap",
                    owner = ?owner,
                    "trap_drain_disconnected",
                );
                // Driver task dropped its sender without producing a result (it
                // panicked or was cancelled). Resume the process with
                // `{error, closed}` rather than leak a permanently-parked
                // process -- the same shape a real socket close yields, so user
                // code on the `{error, _}` clause handles it without a special
                // case.
                out.push(CompletedTrap {
                    owner: owner.clone(),
                    result: error_closed_term(),
                });
                done.push(owner.clone());
            }
        }
    }

    for owner in done {
        reg.pending.remove(&owner);
    }
    out
}

/// `true` if any trap is currently in flight (parked, awaiting its driver task).
///
/// The drive loop consults this to decide whether the scheduler is genuinely
/// idle (all processes drained and nothing pending) or merely waiting on async
/// I/O: in the latter case it must block on an async-readiness wakeup rather
/// than returning, otherwise a process parked on a trapping `accept` would never
/// be resumed.
pub fn has_pending() -> bool {
    let reg = registry().lock().expect("async-bif registry poisoned");
    !reg.pending.is_empty()
}

/// Cancel any in-flight trap for `owner` (e.g. the process exited before its
/// trap resolved). The driver task may still complete and drop its result on a
/// closed channel; that is harmless.
pub fn cancel(owner: &Pid) {
    let mut reg = registry().lock().expect("async-bif registry poisoned");
    reg.pending.remove(owner);
}

/// Drop every in-flight trap whose owner `keep` returns `false` for. Called by
/// the scheduler each slot with a predicate that is `true` only while the owner
/// is still trap-parked, so a trap for a process that exited via ANY path
/// (signal kill, direct table exit, node sweep) is reaped even if its driver
/// task never completes (a recv on a socket with no data + no close blocks
/// forever). Without this reap, such a trap would linger and `has_pending`
/// would stay `true`, keeping the node loop in its active-yield path
/// indefinitely. This is the single robust site for trap lifecycle cleanup --
/// it does not rely on every exit path remembering to `cancel`.
pub fn retain<F>(mut keep: F)
where
    F: FnMut(&Pid) -> bool,
{
    let mut reg = registry().lock().expect("async-bif registry poisoned");
    // Emit a per-drop trace when the target level is active; skip the before/
    // after bookkeeping entirely otherwise (cheaper than the old trace flag).
    if tracing::enabled!(target: "dreamvm_resources::trap", tracing::Level::TRACE) {
        let before = reg.pending.len();
        reg.pending.retain(|owner, _| {
            let k = keep(owner);
            if !k {
                tracing::trace!(
                    target: "dreamvm_resources::trap",
                    owner = ?owner,
                    "trap_retain_drop",
                );
            }
            k
        });
        let dropped = before - reg.pending.len();
        if dropped > 0 {
            tracing::trace!(
                target: "dreamvm_resources::trap",
                dropped,
                "trap_retain_summary",
            );
        }
    } else {
        reg.pending.retain(|owner, _| keep(owner));
    }
}

/// Set by a trapping BIF body to flag that the just-executed BIF parked its
/// caller rather than returning a value. The interpreter consumes this via
/// [`take_pending_trap`] right after the BIF returns.
pub fn set_pending_trap() {
    PENDING_TRAP.with(|c| c.set(true));
}

/// Read and clear the trap-intent flag. Returns `true` if the most recent BIF on
/// this thread trapped (parked its caller). Called by the interpreter
/// immediately after each synchronous BIF dispatch.
pub fn take_pending_trap() -> bool {
    PENDING_TRAP.with(|c| c.replace(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;
    use std::sync::Mutex as StdMutex;
    use std::sync::mpsc::channel;

    // The registry and the trap-intent thread-local are process-global; serialise
    // the tests that touch them so one test's arm/drain does not race another.
    static TEST_LOCK: StdMutex<()> = StdMutex::new(());

    fn pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
    }

    #[test]
    fn arm_then_drain_returns_completed_trap() {
        let _g = TEST_LOCK.lock().unwrap();
        let (tx, rx) = channel();
        let owner = pid(101);
        arm(owner.clone(), rx);

        // Nothing delivered yet: drain leaves it parked.
        let before: Vec<_> = drain().into_iter().filter(|c| c.owner == owner).collect();
        assert!(before.is_empty(), "trap with no result must stay parked");
        assert!(has_pending(), "armed-but-unresolved trap is pending");

        // Driver task completes.
        tx.send(Term(Repr::Int(42))).unwrap();
        let after: Vec<_> = drain().into_iter().filter(|c| c.owner == owner).collect();
        assert_eq!(after.len(), 1, "completed trap must drain exactly once");
        assert_eq!(after[0].result, Term(Repr::Int(42)));

        // Drained entry is gone.
        let again: Vec<_> = drain().into_iter().filter(|c| c.owner == owner).collect();
        assert!(again.is_empty(), "drained trap must not reappear");
    }

    #[test]
    fn disconnected_channel_resumes_with_error_closed() {
        let _g = TEST_LOCK.lock().unwrap();
        let (tx, rx) = channel::<TrapResult>();
        let owner = pid(202);
        arm(owner.clone(), rx);
        drop(tx); // driver task dropped without sending.

        let drained: Vec<_> = drain().into_iter().filter(|c| c.owner == owner).collect();
        assert_eq!(
            drained.len(),
            1,
            "disconnected trap must resume the process"
        );
        // Must resume with `{error, closed}` rather than park forever.
        match &drained[0].result.0 {
            Repr::Tuple(elems) => {
                assert_eq!(elems.len(), 2, "{{error, closed}} is a 2-tuple");
                assert!(matches!(&elems[0].0, Repr::Atom(_)));
            }
            other => panic!("disconnected trap must resume with a tuple, got {other:?}"),
        }
    }

    #[test]
    fn cancel_removes_pending_trap() {
        let _g = TEST_LOCK.lock().unwrap();
        let (tx, rx) = channel::<TrapResult>();
        let owner = pid(303);
        arm(owner.clone(), rx);
        cancel(&owner);
        // After cancel the registry dropped the receiver, so this send fails --
        // which is exactly the point: a cancelled trap's late result goes
        // nowhere. (The driver task's send dropping on a closed channel is the
        // documented harmless case.)
        let _ = tx.send(Term(Repr::Nil));

        let drained: Vec<_> = drain().into_iter().filter(|c| c.owner == owner).collect();
        assert!(drained.is_empty(), "cancelled trap must not resume");
    }

    #[test]
    fn pending_trap_flag_roundtrips() {
        let _g = TEST_LOCK.lock().unwrap();
        // Clear any residue from a prior test on this thread.
        let _ = take_pending_trap();
        assert!(!take_pending_trap(), "flag starts clear");
        set_pending_trap();
        assert!(take_pending_trap(), "set flag reads true once");
        assert!(!take_pending_trap(), "flag clears after read");
    }
}
