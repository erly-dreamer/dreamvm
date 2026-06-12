//! Cross-scheduler signal transport: [`CrossSchedSignal`] + the MPSC
//! [`Channel`] it travels on (multi-scheduler R1).
//!
//! # What this is
//!
//! The H4 keystone of the multi-scheduler runtime (ADR 0014 /
//! `docs/design/multi-scheduler-runtime.md`). `ProcessTable` is per-scheduler:
//! scheduler A owns the `HashMap<ErlPid, Process>` for the processes *it* runs.
//! A send/signal targeting a pid owned by scheduler B cannot reach B's table
//! directly (`&mut self` single-owner). The mechanism is a per-scheduler MPSC
//! inbox carrying [`CrossSchedSignal`] values to the owning scheduler, drained
//! at slot boundaries (R2); a pid resolves to its home scheduler via the routing
//! function (`dreamvm_sched::routing::home_scheduler`, which needs the
//! scheduler-layer `SchedulerId`).
//!
//! # Layer placement (why here, not in `dreamvm-sched`)
//!
//! This is the *same* placement decision as [`crate::dist_inbox`]:
//! `dreamvm-resources` (layer 5) is the lowest layer both the cross-scheduler
//! payload's producers (BIFs at layer 6, the scheduler at layer 7, tokio I/O
//! tasks) and its single consumer (the owning scheduler) already reach down to.
//! `DistEvent`/`DistInbox` live here for exactly this reason -- a cross-thread
//! payload carried by raw `Term`/`Pid`/`Ref` (layer 4) with no upward edge.
//!
//! It also keeps the transport **loom-buildable**: `dreamvm-sched` transitively
//! depends on `tokio::net` (via `dreamvm-bif-inet`/`-ssl`/`-port`), and
//! `tokio/src/net/mod.rs` is `#![cfg(not(loom))]` -- so the whole `dreamvm-sched`
//! crate cannot compile under `RUSTFLAGS="--cfg loom"`. `dreamvm-resources` has
//! no tokio dependency, so its loom suite (`tests/loom_*.rs`) compiles cleanly;
//! the cross-scheduler-inbox harness joins the existing socket-delivery one
//! here. The scheduler-layer routing function still lives in `dreamvm-sched`,
//! which re-exports `CrossSchedSignal` + `Channel` so callers see one routing
//! surface.
//!
//! # Sans-IO
//!
//! Stays within the layer-5 sans-IO constraint (ADR 0002): `std::sync::Mutex`
//! and `Arc` only under the normal build, loom's model-checked equivalents under
//! `cfg(loom)`. No tokio, no `.await`.

use dreamvm_term::{Pid, Ref, Term};

#[cfg(not(loom))]
use std::sync::{Arc, Mutex};

// Under `cfg(loom)` the `Mutex`/`Arc` are loom's model-checked equivalents so
// the loom harness explores every lock/unlock interleaving. The production build
// uses `std::sync`. Mirrors `crate::socket_delivery`'s loom pattern.
#[cfg(loom)]
use loom::sync::{Arc, Mutex};

/// A signal destined for a process owned by a (possibly different) scheduler.
///
/// At N=1 every target is self-owned, so no `CrossSchedSignal` is ever enqueued
/// in production today (the routing fast path keeps every send on the direct
/// `self.table.send` path). The enum exists so the cross-scheduler transport
/// (R2's per-scheduler inbox) and its loom harness can be built and model-checked
/// before the N>1 flip (R6).
///
/// The variant set mirrors the signal surface the design enumerates as crossing
/// schedulers ("link/unlink, monitor DOWN, exit, group-leader, port-data, timer
/// fire targeting a remote-scheduler pid", `multi-scheduler-runtime.md` H4). It
/// is the same logical surface `dreamvm_process::Signal` carries within one
/// scheduler; `CrossSchedSignal` is the *transport envelope* that carries it to
/// the owning scheduler, where it is applied into the local
/// `Process.signal_queue` / mailbox under that scheduler's `&mut`.
///
/// # Layer note
///
/// Payloads use the layer-4 in-VM wrappers (`Term`, `Pid`, `Ref`) and never the
/// layer-6 `ExitReason` / `Signal` types: `CrossSchedSignal` must stay `Send`
/// and cheap to move across the inbox, exactly as [`crate::dist_inbox::DistEvent`]
/// carries a raw `Term` exit reason and converts at the drain site. The R2 drain
/// converts `Term` -> `ExitReason` before writing to the table.
#[derive(Debug, Clone)]
pub enum CrossSchedSignal {
    /// A message sent to `target`'s mailbox (`Pid ! Msg`, `erlang:send/2,3`,
    /// `{Name, Node}` resolved to a local pid on another scheduler).
    Send {
        /// The owning-scheduler-local destination pid.
        target: Pid,
        /// The message term.
        msg: Term,
    },
    /// A link request from `from` to `target` (`erlang:link/1`). The target
    /// scheduler records the reverse link under its `&mut`.
    Link {
        /// The process being linked to (owned by the destination scheduler).
        target: Pid,
        /// The linking process (the sender's pid).
        from: Pid,
    },
    /// An unlink request (`erlang:unlink/1`).
    Unlink {
        /// The process being unlinked from.
        target: Pid,
        /// The unlinking process.
        from: Pid,
    },
    /// A monitor establishment (`erlang:monitor/2`): `from` watches `target`
    /// under monitor `mref`. The target scheduler records the watcher.
    Monitor {
        /// The monitored process.
        target: Pid,
        /// The watching process.
        from: Pid,
        /// The monitor reference minted by the watcher.
        mref: Ref,
    },
    /// A monitor teardown (`erlang:demonitor/1`).
    Demonitor {
        /// The monitored process.
        target: Pid,
        /// The monitor reference to drop.
        mref: Ref,
    },
    /// A `'DOWN'` delivery to a watcher whose monitored process exited on
    /// another scheduler. `target` is the watcher; `mref` keys the monitor;
    /// `reason` is the exit reason term.
    MonitorDown {
        /// The watcher receiving the `'DOWN'`.
        target: Pid,
        /// The monitor reference.
        mref: Ref,
        /// The monitored process that went down.
        watched: Pid,
        /// The exit reason term (converted to `ExitReason` at the drain site).
        reason: Term,
    },
    /// An exit signal (`erlang:exit/2`, link propagation across schedulers).
    /// `target` is the recipient; `from` is the signalling process; `reason` is
    /// the exit reason term.
    Exit {
        /// The process receiving the exit signal.
        target: Pid,
        /// The process sending the exit signal.
        from: Pid,
        /// The exit reason term.
        reason: Term,
    },
    /// A group-leader change (`erlang:group_leader/2`) targeting a process on
    /// another scheduler.
    GroupLeader {
        /// The process whose group leader is being set.
        target: Pid,
        /// The new group-leader pid.
        group_leader: Pid,
    },
}

impl CrossSchedSignal {
    /// The owning-scheduler-local pid this signal is destined for.
    ///
    /// The router uses this to pick the destination scheduler's inbox via the
    /// routing function.
    pub fn target(&self) -> &Pid {
        match self {
            CrossSchedSignal::Send { target, .. }
            | CrossSchedSignal::Link { target, .. }
            | CrossSchedSignal::Unlink { target, .. }
            | CrossSchedSignal::Monitor { target, .. }
            | CrossSchedSignal::Demonitor { target, .. }
            | CrossSchedSignal::MonitorDown { target, .. }
            | CrossSchedSignal::Exit { target, .. }
            | CrossSchedSignal::GroupLeader { target, .. } => target,
        }
    }
}

// ---------------------------------------------------------------------------
// Channel<T> -- the MPSC transport the per-scheduler inbox (R2) is built on.
// ---------------------------------------------------------------------------

type Inner<T> = Arc<Mutex<Vec<T>>>;

/// A minimal multi-producer / single-consumer FIFO channel.
///
/// This is the transport the per-scheduler cross-scheduler inbox (R2) is built
/// on. It generalises the proven [`crate::dist_inbox::DistInbox`] pattern: an
/// `Arc<Mutex<Vec<T>>>` split into a cloneable [`Sender`] (producers push) and a
/// single [`Receiver`] (the owning scheduler drains the whole buffer at a slot
/// boundary). The whole-buffer drain keeps the lock all-but-uncontended (one
/// `Vec::push` per producer, one `mem::take` per consumer).
///
/// Landed in R1 -- ahead of the R2 inbox wiring -- so loom harness #1 can model
/// FIFO + no-loss of [`CrossSchedSignal`] values across concurrent producers
/// now, per the R1 DoD ("loom harness #1 (inbox) lands against a
/// `Channel<CrossSchedSignal>` even though only one scheduler exists").
///
/// Generic over the payload so the inbox can carry `CrossSchedSignal` and the
/// loom harness can also exercise it with a cheap stand-in payload. `Channel` is
/// a zero-state factory (like [`crate::dist_inbox::DistInbox`]): the backing
/// buffer lives in the `(Sender, Receiver)` pair `new` returns.
pub struct Channel<T>(std::marker::PhantomData<T>);

/// The producer half of a [`Channel`]. Cloneable; every scheduler (and tokio
/// I/O task) holds a clone of the owning scheduler's sender.
pub struct Sender<T>(Inner<T>);

/// The consumer half of a [`Channel`]. Held by the owning scheduler, which
/// drains the buffer at each slot boundary.
pub struct Receiver<T>(Inner<T>);

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Sender(Arc::clone(&self.0))
    }
}

impl<T> Channel<T> {
    /// Create a matched `(sender, receiver)` pair sharing one backing buffer.
    ///
    /// Follows the `std::sync::mpsc::channel` ownership model: producers call
    /// [`Sender::send`]; the single consumer calls [`Receiver::drain`].
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> (Sender<T>, Receiver<T>) {
        let inner: Inner<T> = Arc::new(Mutex::new(Vec::new()));
        (Sender(Arc::clone(&inner)), Receiver(inner))
    }
}

impl<T> Sender<T> {
    /// Enqueue one value. Never blocks beyond acquiring the lock for a single
    /// `Vec::push`.
    pub fn send(&self, value: T) {
        self.0
            .lock()
            .expect("cross-sched inbox poisoned")
            .push(value);
    }
}

impl<T> Receiver<T> {
    /// Drain the whole buffer, returning queued values in FIFO order.
    pub fn drain(&self) -> Vec<T> {
        let mut guard = self.0.lock().expect("cross-sched inbox poisoned");
        std::mem::take(&mut *guard)
    }

    /// `true` if no value is currently queued.
    pub fn is_empty(&self) -> bool {
        self.0
            .lock()
            .expect("cross-sched inbox poisoned")
            .is_empty()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn test_pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
        Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
    }

    #[test]
    fn cross_sched_signal_target_matches_constructed_pid() {
        let p = test_pid(7);
        let sig = CrossSchedSignal::Send {
            target: p.clone(),
            msg: Term::atom(erly_symbols::Atom::from_utf8(b"hello").expect("valid")),
        };
        assert_eq!(sig.target(), &p);
    }

    #[test]
    fn channel_preserves_fifo_across_drain() {
        let (tx, rx) = Channel::<u32>::new();
        tx.send(1);
        tx.send(2);
        tx.send(3);
        assert!(!rx.is_empty());
        assert_eq!(rx.drain(), vec![1, 2, 3]);
        assert!(rx.is_empty());
        assert_eq!(rx.drain(), Vec::<u32>::new());
    }

    #[test]
    fn channel_sender_clone_shares_buffer() {
        let (tx, rx) = Channel::<u32>::new();
        let tx2 = tx.clone();
        tx.send(10);
        tx2.send(20);
        assert_eq!(rx.drain(), vec![10, 20]);
    }
}
