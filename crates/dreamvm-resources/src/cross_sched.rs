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
    /// An introspection request (`erlang:process_info(OtherPid, Key)` for a
    /// snapshot key) routed to the target's owning scheduler (observability
    /// O4a, ADR 0016 / `docs/design/observability-o4-introspection.md`).
    ///
    /// Unlike every other variant -- all fire-and-forget -- this is the first
    /// *request/reply* signal. The target's owning scheduler does NOT answer it
    /// at the drain (the live `call_stack`/`pdict`/`ip` live in the layer-7
    /// `ProcessImpl`, materialised only when the interpreter runs the target's
    /// slot). Instead the drain PARKS it onto the target `Process`'s
    /// `pending_introspect` field; the interpreter drains that at the target's
    /// next slot, snapshots its own state via `process_info_self_exec_state`
    /// (the SAME builder the self-case uses -- one builder, two entry points,
    /// OTP's invariant), and delivers the result back.
    ///
    /// This variant carries only the layer-4 `Pid`/`Ref` identity + a compact
    /// item set, so it stays `Send` + `Clone` and cheap on the inbox (the
    /// layer-note discipline). The reply transport is NOT in this enum: at N=1
    /// the interpreter elides the inbox hop and parks directly onto the local
    /// target with an [`IntrospectReply`] cell the trapped requester polls; the
    /// N>1 reply-routing (a mailbox `{req_ref, Result}` via `table.send`) is the
    /// R6 pickup (the drain arm + this variant lie dormant at N=1, exactly as
    /// the other variants do today).
    IntrospectRequest {
        /// The process to introspect (owning-scheduler-local).
        target: Pid,
        /// The process that gets the reply (the trapped requester).
        requester: Pid,
        /// Correlates the reply to the requester's trapped `process_info` BIF.
        req_ref: Ref,
        /// Which snapshot keys to compute.
        items: IntrospectItems,
    },
    /// A `check_process_code` live-frame request (`soft_purge` / `purge`,
    /// observability O4d, ADR 0016 / `docs/design/observability-o4-introspection.md`).
    ///
    /// The same self-serve-at-next-slot shape as [`Self::IntrospectRequest`],
    /// but the target's per-process op is a BOOLEAN frame scan, not a key-term
    /// build: "does this process have a live frame (continuation pointer / return
    /// address) into the OLD instance of `module`?" The DREAM analogue of OTP's
    /// `ERTS_PSTT_CPC` system task (`erl_process.c`, `beam_bif_load.c`
    /// `check_process_code`). The purge orchestrator fans these out across every
    /// process and collects: `soft_purge` refuses iff any process answers `true`.
    ///
    /// `module` is the layer-4 module-name atom (a `Term`); the OLD-instance
    /// identity itself (the `Arc<DreamModule>` generation) lives at the interp
    /// layer and is resolved at the serve point from the code server, so it
    /// cannot ride this layer-5 envelope -- only the name does. The reply rides
    /// the same [`IntrospectReply`] cell (a boolean `Term`).
    ///
    /// Dormant at N=1 (the purge orchestrator elides the inbox hop and parks the
    /// request directly onto each local target); the cross-scheduler fan-out is
    /// the R6 pickup, co-designed with the N>1 quiesce barrier (the one
    /// genuinely-new N>1 primitive O4d needs -- see the O4 design doc section 6).
    CheckProcessCode {
        /// The process to scan (owning-scheduler-local).
        target: Pid,
        /// The purge orchestrator that gets the boolean verdict.
        requester: Pid,
        /// Correlates the reply to the trapped purge BIF.
        req_ref: Ref,
        /// The module whose OLD instance the scan looks for (name atom).
        module: Term,
    },
}

/// Which execution-state snapshot keys an [`CrossSchedSignal::IntrospectRequest`]
/// asks the target to compute -- the DREAM analogue of OTP's `item_ix[]` array
/// (`erl_proc_sig_queue.c` process-info request).
///
/// O4a ships exactly one key (`current_stacktrace`) to prove the request /
/// serve / reply round-trip end-to-end. O4b adds the stack + dictionary keys
/// (`dictionary`, `{dictionary, Key}`, `stack_size`, `catchlevel`, `label`,
/// `backtrace`); O4c extends further (`current_function`,
/// `garbage_collection_info`, ...). The variant is `#[non_exhaustive]`-free
/// per ADR 0007 (pre-1.0, no API hardening) and grows additively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntrospectItems {
    /// `process_info(Pid, current_stacktrace)` -- the O4a proof key.
    CurrentStacktrace,
    /// `process_info(Pid, dictionary)` -- the full process dictionary as a
    /// `[{K, V}]` list (O4b). OTP `ERTS_PI_IX_DICTIONARY`.
    Dictionary,
    /// `process_info(Pid, {dictionary, Key})` -- a single dictionary entry,
    /// `undefined` when absent (O4b). The looked-up key rides in the request
    /// (OTP `ERTS_PI_IX_DICTIONARY_LOOKUP`, the `ERTS_PI_FLAG_KEY_TUPLE2`
    /// arm). It is a plain `Term` carried by the layer-4 envelope, exactly as
    /// [`CrossSchedSignal::Send`]'s `msg` is -- it stays `Send` + `Clone`.
    DictionaryKey(Term),
    /// `process_info(Pid, stack_size)` -- the target's stack size in words
    /// (O4b). OTP `ERTS_PI_IX_STACK_SIZE` (`STACK_START - stop`); DREAM serves
    /// it via the snapshot because the Y-stack lives in the layer-7
    /// `ProcessImpl` (the observable `{stack_size, N}` term is identical).
    StackSize,
    /// `process_info(Pid, catchlevel)` -- the depth of active `catch`/`try`
    /// frames (O4b). OTP `ERTS_PI_IX_CATCHLEVEL` (`make_small(catchlevel(rp))`);
    /// DREAM's catch stack lives in the layer-7 `ProcessImpl`, so it routes via
    /// the snapshot (the `{catchlevel, N}` term is identical).
    CatchLevel,
    /// `process_info(Pid, label)` -- the `'$process_label'` pdict entry, or
    /// `undefined` when unset (O4b). OTP `ERTS_PI_IX_LABEL`.
    Label,
    /// `process_info(Pid, backtrace)` -- the text stack dump as a binary
    /// (O4b). OTP `ERTS_PI_IX_BACKTRACE` (`erts_stack_dump`).
    Backtrace,
    /// `process_info(Pid, current_function)` -- the target's currently-executing
    /// `{M, F, A}` (or `undefined`) (O4c). OTP `ERTS_PI_IX_CURRENT_FUNCTION`
    /// (`current_function`, `erl_bif_info.c:2341`); the MFA is derived from the
    /// target's live `ip` + `call_stack`, which live in the layer-7
    /// `ProcessImpl`, so it routes via the snapshot.
    CurrentFunction,
    /// `process_info(Pid, current_location)` -- the target's current
    /// `{M, F, A, Loc}` with location info (O4c). OTP
    /// `ERTS_PI_IX_CURRENT_LOCATION` (the `full_info` arm of
    /// `current_function`). DREAM has no source locations at v0.6, so `Loc` is
    /// `[]` (the additive structural difference O4a documented for
    /// `current_stacktrace` frames); the observable 4-tuple shape is identical.
    CurrentLocation,
    /// `process_info(Pid, garbage_collection_info)` -- the 11-key GC-counter
    /// proplist in OTP's fixed order (O4c). OTP
    /// `ERTS_PI_IX_GARBAGE_COLLECTION_INFO` (`erts_process_gc_info`,
    /// `erl_gc.c:3627-3695`). One element (`stack_size`) needs the layer-7
    /// Y-stack, so the whole key routes via the snapshot for a consistent
    /// point-in-time view (the values come from `Process::gc_info_snapshot`
    /// plus the interp's `y_top`; allocator-dependent counts are pinned
    /// structurally, not byte-exact -- the O4 design's section-8 rule).
    GcInfo,
    /// `check_process_code` live-frame scan (`soft_purge` / `purge`, O4d). NOT a
    /// `process_info` key-term build: the per-process op is a BOOLEAN -- "does
    /// this process hold a live frame (continuation pointer / return address)
    /// into the OLD instance of the carried module?" -- the DREAM analogue of
    /// OTP's `check_process_code` `is_CP` stack scan (`beam_bif_load.c:1175`).
    /// The carried `Term` is the module-name atom; the serve point resolves the
    /// OLD-instance `Arc<DreamModule>` (the generation identity, layer 6/7) from
    /// the code server and scans this process's `cur_module` / `dispatch_module`
    /// / `call_stack` frame modules by `Arc::ptr_eq`. The reply is a boolean
    /// `Term` (`true` / `false`) on the shared [`IntrospectReply`] cell. Unlike
    /// the `process_info` snapshot keys, this one fans out to EVERY process and
    /// the orchestrator collects (a barrier over N replies), not a single-target
    /// request/reply (O4 design section 3).
    CheckProcessCode(Term),
}
/// (observability O4a).
///
/// At N=1 the requester and target share one scheduler thread. The requester's
/// `process_info` BIF traps on a future that polls this cell; the target's
/// interpreter slot fills it via [`IntrospectReply::deliver`]. The scheduler
/// polls the trap future at each slot boundary (`resume_completed_traps`, the
/// landed trap substrate) with a noop waker, so no real waker wiring is needed
/// -- a filled cell is observed on the next poll.
///
/// # Why a hand-rolled `Arc<Mutex<Option<Term>>>` and not `tokio::sync::oneshot`
///
/// `dreamvm-resources` is layer 5 and stays tokio-free so its loom suite
/// compiles under `--cfg loom` (the same reason `CrossSchedSignal` lives here).
/// A `std::sync::Mutex` cell is loom-model-checkable; a tokio oneshot is not.
/// The cell is the reply analogue of the [`Channel`] request transport.
///
/// # N>1 (R6) note
///
/// At N>1 a cross-scheduler requester cannot share an `Arc` poll-cell with a
/// target on another thread and have the trap resume cheaply (the requester's
/// scheduler must observe the fill). The N>1 reply route is a mailbox
/// `{req_ref, Result}` message via `table.send` (the existing cross-sched Send
/// path) plus a `req_ref` -> trapped-requester resume registry. That wiring is
/// the documented R6 pickup; O4a's cell is the N=1-correct transport and the
/// loom round-trip proof.
#[derive(Clone)]
pub struct IntrospectReply {
    cell: Arc<Mutex<Option<Term>>>,
}

impl IntrospectReply {
    /// Create an empty reply cell. The requester holds one clone (its trap
    /// future polls it); the parked request on the target holds the other (the
    /// serve point fills it).
    pub fn new() -> Self {
        IntrospectReply {
            cell: Arc::new(Mutex::new(None)),
        }
    }

    /// Fill the cell with the computed result. Called by the target's
    /// interpreter slot once it has snapshotted its own execution state. A
    /// second `deliver` overwrites (never happens: one request, one serve).
    pub fn deliver(&self, result: Term) {
        *self.cell.lock().expect("introspect reply cell poisoned") = Some(result);
    }

    /// Take the result if it has been delivered, leaving the cell empty.
    /// Returns `None` while the request is still in flight; the trap future
    /// returns `Poll::Pending` and is re-polled next slot.
    pub fn take(&self) -> Option<Term> {
        self.cell
            .lock()
            .expect("introspect reply cell poisoned")
            .take()
    }

    /// `true` once the serve point has filled the cell, WITHOUT consuming it.
    ///
    /// The O4d purge fan-out (observability O4d) polls many cells to decide
    /// when every candidate has replied; the trapped orchestrator then `take`s
    /// each verdict exactly once on resume. A non-consuming peek is needed so
    /// the readiness check and the verdict read are separate steps.
    pub fn is_delivered(&self) -> bool {
        self.cell
            .lock()
            .expect("introspect reply cell poisoned")
            .is_some()
    }
}

impl Default for IntrospectReply {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for IntrospectReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pending = self.cell.lock().map(|g| g.is_none()).unwrap_or(true);
        f.debug_struct("IntrospectReply")
            .field("pending", &pending)
            .finish()
    }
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
            | CrossSchedSignal::GroupLeader { target, .. }
            | CrossSchedSignal::IntrospectRequest { target, .. }
            | CrossSchedSignal::CheckProcessCode { target, .. } => target,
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

    #[test]
    fn introspect_request_target_matches_constructed_pid() {
        let target = test_pid(7);
        let requester = test_pid(8);
        let req_ref = Ref::new(
            erly_symbols::Ref::new(
                erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom"),
                0,
                &[1, 0, 0],
            )
            .expect("valid ref"),
        );
        let sig = CrossSchedSignal::IntrospectRequest {
            target: target.clone(),
            requester,
            req_ref,
            items: IntrospectItems::CurrentStacktrace,
        };
        // The router picks the target's home scheduler -- never the requester's.
        assert_eq!(sig.target(), &target);
    }

    #[test]
    fn introspect_items_dictionary_key_carries_lookup_key() {
        // The `{dictionary, Key}` form (O4b) carries the looked-up key in the
        // request envelope -- a plain `Term`, like `Send`'s `msg`. The variant
        // stays `Clone` + `PartialEq` so the request can be parked and compared.
        let lookup_key = Term::atom(erly_symbols::Atom::from_utf8(b"colour").expect("valid"));
        let item = IntrospectItems::DictionaryKey(lookup_key.clone());
        assert_eq!(item.clone(), IntrospectItems::DictionaryKey(lookup_key));
        // A different key is a different item (PartialEq is structural).
        let other = Term::atom(erly_symbols::Atom::from_utf8(b"count").expect("valid"));
        assert_ne!(item, IntrospectItems::DictionaryKey(other));
    }

    #[test]
    fn check_process_code_target_matches_constructed_pid() {
        // O4d: the purge orchestrator fans out a CheckProcessCode per process;
        // the router still picks the SCANNED target's home scheduler, never the
        // orchestrator's (same `target()` contract as every other variant).
        let target = test_pid(11);
        let requester = test_pid(12);
        let req_ref = Ref::new(
            erly_symbols::Ref::new(
                erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom"),
                0,
                &[2, 0, 0],
            )
            .expect("valid ref"),
        );
        let module = Term::atom(erly_symbols::Atom::from_utf8(b"phoenix_worker").expect("valid"));
        let sig = CrossSchedSignal::CheckProcessCode {
            target: target.clone(),
            requester,
            req_ref,
            module,
        };
        assert_eq!(sig.target(), &target);
    }

    #[test]
    fn check_process_code_item_carries_module_name() {
        // The boolean op carries only the layer-4 module-name atom; the
        // OLD-instance Arc identity is resolved at the interp serve point.
        let m = Term::atom(erly_symbols::Atom::from_utf8(b"phoenix_worker").expect("valid"));
        let item = IntrospectItems::CheckProcessCode(m.clone());
        assert_eq!(item.clone(), IntrospectItems::CheckProcessCode(m));
        let other = Term::atom(erly_symbols::Atom::from_utf8(b"other_mod").expect("valid"));
        assert_ne!(
            IntrospectItems::CheckProcessCode(Term::atom(
                erly_symbols::Atom::from_utf8(b"phoenix_worker").expect("valid")
            )),
            IntrospectItems::CheckProcessCode(other)
        );
    }

    #[test]
    fn introspect_reply_round_trips_the_result() {
        let reply = IntrospectReply::new();
        // In flight: nothing delivered yet, so the trap future would poll Pending.
        assert!(reply.take().is_none());

        // The serve point fills the cell; the requester (a clone, modelling the
        // cross-thread share) observes it exactly once.
        let serve_side = reply.clone();
        serve_side.deliver(Term::int(42));

        let got = reply.take().expect("delivered result must be observable");
        assert_eq!(got, Term::int(42));
        // Taken once: the cell is now empty again (no double-resume).
        assert!(reply.take().is_none());
    }
}
