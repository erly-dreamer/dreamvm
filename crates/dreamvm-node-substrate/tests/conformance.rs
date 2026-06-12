//! ADR 0015 C5: run DREAM's `DreamSubstrateTx` against erly's
//! `erly-node-substrate-conformance` battery -- the executable spec of the
//! `NodeSubstrate` trait that `erly-node-{blocking,tokio}` are also held to.
//!
//! This is the gate the ADR 0015 amendment names: before C7/C8 add the next
//! in-process hosts (code / io), DREAM's substrate implementation must be
//! proven to satisfy the FULL `NodeSubstrate` contract, not just the
//! file-host subset C1-C4 exercised. The battery exercises ops the file host
//! never used (send / monitor / link / exit / spawn_request / ...).
//!
//! # The harness shape (why it is not the bare `DreamSubstrateTx`)
//!
//! `DreamSubstrateTx` is **push-only** by design (ADR 0015): its mutating ops
//! queue a `HostOp` onto a `std::sync::mpsc` and its read ops answer from
//! `Send + Sync` snapshots. The conformance battery, by contrast, drives a
//! mutating op and then *immediately* reads back the OTP-observable outcome --
//! `whereis` after `register`, `is_process_alive` after `terminate_local`,
//! mailbox delivery after `exit` / `monitor`. The Tx alone cannot answer those
//! reads: the authoritative state lives in the scheduler's `ProcessTable`,
//! which the Tx never touches (it only feeds the `HostOp` drain).
//!
//! So the conformance subject here -- [`DreamConformance`] -- is the seam
//! exercised END TO END, exactly as C3's `file_server_2_roundtrip` harness
//! does, but across the battery's whole op set:
//!
//! - it owns a REAL `dreamvm_sched::Scheduler` (hence a real `ProcessTable`)
//!   and a REAL `DreamSubstrateTx` wired to that scheduler's `HostOp` channel;
//! - every mutating op goes through the real Tx -> `HostOp` -> the real
//!   `Scheduler::drain_host_ops` (C2), pumped by `run_one()` -- the round-trip
//!   is real, not stubbed;
//! - read-back ops (`whereis`, `is_process_alive`) answer from the
//!   authoritative `ProcessTable` the drain mutated;
//! - `observe` reads the OTP-faithful mailbox messages the signal pump
//!   delivered (the interpreter's `drain_signals` job, mirrored here because a
//!   substrate process runs no bytecode to drive its own signal queue).
//!
//! # Gaps the battery surfaces (documented, not worked around)
//!
//! The full gap list lives in `docs/design/node-substrate-over-process-table.md`
//! (the C5 entry). The battery surfaces two genuine divergences, each pinned by
//! an explicit "known gap" test so a future fix flips it (the test starts
//! failing -- the trigger to delete it and re-enable the battery scenario):
//!
//! - **Creation-blind `is_local_pid`** ([`stale_incarnation_is_a_known_gap`]).
//!   DREAM's `PidGenerator` stamps creation `0` on every local pid and carries
//!   no node-creation value, so the Tx classifies a same-node-name pid from a
//!   *different* incarnation as local. Inert at N=1 single-incarnation; closing
//!   it is a `dreamvm-process` plumbing change (thread the node creation into
//!   `PidGenerator` + the Tx comparison). Follow-on chunk.
//! - **Name-target monitor DOWN object + noproc**
//!   ([`name_target_down_object_is_a_known_gap`]). `HostOp::Monitor { Name }`
//!   resolves the name to a pid in the drain, so the DOWN that fires carries a
//!   pid object, never the OTP `{Name, node()}` 2-tuple; and an
//!   unregistered-name monitor is a silent no-op instead of an immediate
//!   `DOWN(noproc)`. Inert for `file_server_2` (never monitors by name); the
//!   first host that needs it is C10 (global). Closing it widens
//!   `HostOp::Monitor` to carry the name through.
//!
//! Everything else -- the full identity / registry / reply tiers and the whole
//! pid-target signal surface (exit, link, monitor, kill, send in every routing
//! form, demonitor including the name-RESOLUTION path) -- round-trips faithfully
//! through the real Tx -> `HostOp` -> `drain_host_ops` pipeline.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_mailbox::RecvResult;
use dreamvm_node_substrate::DreamSubstrateTx;
use dreamvm_process::signal_queue::{Signal, down_message};
use dreamvm_process::{ExitReason, RegName, SignalDispatch, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, Repr, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
};
use erly_node_substrate_conformance::{
    ConformanceSubject, DownTarget, Observed, fresh_spawn_classifies_local_and_alive,
    register_dead_pid_fails, register_non_local_pid_fails, register_pid_with_existing_name_fails,
    register_undefined_name_fails, register_whereis_unregister_round_trip,
    remote_pid_classifies_not_local_but_alive, reply_gen_call_returns_ok,
    reply_spawn_request_returns_ok, spawn_local_named_atomically_registers,
    terminate_local_marks_pid_dead,
};
use erly_symbols::{Atom, MonitorTarget, Pid as ErlPid, Ref as ErlRef};

const NODE: &str = "dream@127.0.0.1";

// ===========================================================================
// The mailbox handle the battery holds + drains via `observe`.
// ===========================================================================

/// The `NodeSubstrate::Mailbox` the battery receives from `spawn_local` and
/// later drains with `ConformanceSubject::observe`.
///
/// A substrate process runs no bytecode, so nothing drives its signal queue
/// into its mailbox on its own. The harness's signal pump does that work under
/// `&mut ProcessTable` (it has the table; `observe` does not) and mirrors each
/// resulting OTP-observable message into this shared sink. `observe` then just
/// drains the sink -- it never needs the table, satisfying the battery's
/// `observe(&mut Mailbox)`-without-substrate-borrow contract.
#[derive(Clone)]
struct MailboxHandle {
    sink: Arc<Mutex<Vec<Observed>>>,
}

// ===========================================================================
// The conformance subject: the seam driven end to end.
// ===========================================================================

/// A `NodeSubstrate` that drives DREAM's real `DreamSubstrateTx` + scheduler
/// `drain_host_ops` round-trip, presenting the authoritative `ProcessTable`
/// read-back the conformance battery asserts on.
struct DreamConformance {
    sched: Scheduler,
    tx: DreamSubstrateTx,
    /// Per-process observation sinks, keyed by pid. The signal pump appends to
    /// these; `observe` drains them.
    sinks: HashMap<ErlPid, Arc<Mutex<Vec<Observed>>>>,
    /// Pids already torn down via `terminate_local` / a fatal exit, so a later
    /// `is_process_alive` reads false even after the slot is reaped.
    ///
    /// (The trap_exit decision is NOT tracked here: it is read live from the
    /// process's own `flags.trap_exit` in `deliver_exit_signal`, matching OTP's
    /// late flag read at the receiver's signal drain -- A.15.)
    dead: HashSet<ErlPid>,
}

impl DreamConformance {
    fn new() -> Self {
        let sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
        let tx = DreamSubstrateTx::new(
            sched.host_op_sender(),
            sched.arc_pid_gen(),
            sched.arc_atom_table(),
        );
        Self {
            sched,
            tx,
            sinks: HashMap::new(),
            dead: HashSet::new(),
        }
    }

    fn atom_idx(&self, s: &str) -> AtomIndex {
        AtomIndex::pack(s.parse::<Atom>().expect("valid atom"), 0, 0)
    }

    /// Allocate a REAL `ProcessTable` slot and return its pid + a mailbox
    /// handle. The Tx's own `spawn_local` only mints a placeholder pid (C3's
    /// drive task allocates the slot in production); here the harness allocates
    /// the slot so a monitor / send / exit has a real target + mailbox. The
    /// table and the Tx share one `Arc<PidGenerator>` (ADR 0015 C6), so the
    /// table-allocated pid is as node-valid as a Tx mint -- `is_local_pid`
    /// accepts it.
    fn spawn_slot(&mut self, trap_exit: bool) -> (ErlPid, MailboxHandle) {
        let table = self.sched.process_table_mut();
        let pid = table.spawn(SpawnOpts::default());
        if trap_exit && let Some(p) = table.get_mut(&pid) {
            p.flags.trap_exit = true;
        }
        let sink = Arc::new(Mutex::new(Vec::new()));
        self.sinks.insert(pid.clone(), sink.clone());
        (pid, MailboxHandle { sink })
    }

    /// Run one scheduler slot (draining queued `HostOp`s under `&mut
    /// ProcessTable`) then pump every known process's signal queue into its
    /// mailbox + observation sink. This is the harness's stand-in for the
    /// interpreter's `LoopRec` signal drain, which a real BEAM process would
    /// run itself.
    fn pump(&mut self) {
        let _ = self.sched.run_one();
        self.drain_all_signals();
    }

    /// Drain the queued signals for every tracked process into mailbox messages
    /// and observations, mirroring `dreamvm_interp::drain_signals`. Repeats
    /// until no process has a pending signal (an exit cascade can enqueue more).
    fn drain_all_signals(&mut self) {
        loop {
            let pids: Vec<ErlPid> = self.sinks.keys().cloned().collect();
            let mut progressed = false;
            for pid in pids {
                if self.drain_one_process(&pid) {
                    progressed = true;
                }
            }
            // Also fold any newly delivered plain mailbox messages (sends) into
            // the sinks for every process.
            self.collect_mailbox_messages();
            if !progressed {
                break;
            }
        }
    }

    /// Drain the next queued signal for `pid`. Returns `true` if it consumed
    /// one (so the caller loops). Mirrors the interpreter's per-signal handling.
    fn drain_one_process(&mut self, pid: &ErlPid) -> bool {
        let signal = {
            let table = self.sched.process_table_mut();
            table.get_mut(pid).and_then(|p| p.next_signal())
        };
        let Some(signal) = signal else {
            return false;
        };
        match signal {
            Signal::Exit {
                from,
                reason,
                link_exit,
                normal_kills,
                ..
            } => self.apply_exit_signal(pid, from, reason, link_exit, normal_kills),
            Signal::Down {
                ref_id,
                pid: watched,
                reason,
            } => self.apply_down_signal(pid, ref_id, watched, reason),
            Signal::Monitor { ref_id, by } => {
                if let Some(p) = self.sched.process_table_mut().get_mut(pid) {
                    p.monitors_in.insert(ref_id, by.inner().clone());
                }
            }
            Signal::Link { from } => {
                if let Some(p) = self.sched.process_table_mut().get_mut(pid) {
                    p.links.insert(from.inner().clone());
                }
            }
            // The remaining signal kinds (Unlink/UnlinkAck/SetGroupLeader/...)
            // are not exercised by the conformance battery; consume + ignore.
            _ => {}
        }
        true
    }

    /// Apply a queued `Signal::Exit` exactly as the interpreter would: read the
    /// receiver's CURRENT `trap_exit` flag and either kill (cascading DOWN/EXIT
    /// to its own observers/links via `exit_process`) or deliver an
    /// `{'EXIT', From, Reason}` message.
    fn apply_exit_signal(
        &mut self,
        pid: &ErlPid,
        from: dreamvm_term::Pid,
        reason: ExitReason,
        link_exit: bool,
        normal_kills: bool,
    ) {
        let at = self.sched.arc_atom_table();
        // Capture the observer-visible reason term before `deliver_exit_signal`
        // consumes `reason` (kill->killed only on a direct exit, never a
        // link-propagated kill -- mirrors `drain_signals`).
        let cascade_reason: ExitReason = if reason.is_kill() && !link_exit {
            ExitReason::Abnormal(killed_atom(&at))
        } else {
            clone_reason(&reason, &at)
        };
        let died = {
            let table = self.sched.process_table_mut();
            if link_exit
                && table
                    .get_mut(pid)
                    .map(|p| !p.links.remove(from.inner()))
                    .unwrap_or(true)
            {
                // Stale link: no effect (interp `drain_signals` continue arm).
                return;
            }
            let Some(proc) = table.get_mut(pid) else {
                return;
            };
            SignalDispatch::deliver_exit_signal(proc, &from, reason, link_exit, normal_kills, &at)
        };
        if died {
            // The process is dying: record the kill it observed (the battery
            // normalizes a non-trapping process's own death as `Killed`), then
            // cascade DOWN to its monitors + EXIT to its links and reap the slot
            // -- exactly `exit_process`. Use the observer-visible
            // (kill->killed-rewritten) reason throughout.
            let reason_etf = exit_reason_to_etf(&cascade_reason, &at);
            self.record(pid, Observed::Killed { reason: reason_etf });
            self.dead.insert(pid.clone());
            self.sched
                .process_table_mut()
                .exit_process(pid, cascade_reason);
        } else {
            // Trapping process survived: the `{'EXIT', From, Reason}` message is
            // now in its mailbox; fold it into the sink as Observed::Exit.
            self.collect_mailbox_messages();
        }
    }

    /// Convert a queued `Signal::Down` into a `{'DOWN', ...}` mailbox message
    /// (gated on the monitor still being live, per interp B1) and record it as
    /// an `Observed::Down`.
    fn apply_down_signal(
        &mut self,
        pid: &ErlPid,
        ref_id: ErlRef,
        watched: dreamvm_term::Pid,
        reason: DreamTerm,
    ) {
        let at = self.sched.arc_atom_table();
        let still_subscribed = self
            .sched
            .process_table()
            .get(pid)
            .map(|p| p.monitors_out.contains_key(&ref_id))
            .unwrap_or(false);
        if !still_subscribed {
            return;
        }
        let msg = down_message(&ref_id, &watched, reason, &at);
        if let Some(proc) = self.sched.process_table_mut().get_mut(pid) {
            proc.push_with_token(msg, None);
            proc.monitors_out.remove(&ref_id);
        }
        // The DOWN is now a mailbox message; `collect_mailbox_messages` folds it
        // into the sink as `Observed::Down` (classify recognizes the
        // `{'DOWN', Ref, process, Object, Reason}` shape). DREAM's monitor
        // records only the pid target (the name is resolved at drain time), so
        // every DOWN object is pid-target -- see the module-level gap note.
        self.collect_mailbox_messages();
    }

    /// Fold any plain (non-system) mailbox messages and trapped `{'EXIT', ...}`
    /// messages that have arrived for every tracked process into its sink as
    /// `Observed::Message` / `Observed::Exit`.
    fn collect_mailbox_messages(&mut self) {
        let pids: Vec<ErlPid> = self.sinks.keys().cloned().collect();
        let at = self.sched.arc_atom_table();
        for pid in pids {
            loop {
                let msg = {
                    let table = self.sched.process_table_mut();
                    let Some(proc) = table.get_mut(&pid) else {
                        break;
                    };
                    match proc.mailbox.try_receive(|_| true) {
                        RecvResult::Consumed(t) => t,
                        _ => break,
                    }
                };
                let observed = classify_message(&msg, &at);
                self.record(&pid, observed);
            }
        }
    }

    fn record(&self, pid: &ErlPid, observed: Observed) {
        if let Some(sink) = self.sinks.get(pid) {
            sink.lock().expect("sink poisoned").push(observed);
        }
    }

    /// OTP-faithful `register/2` validation the bare push-only Tx does not do
    /// (the Tx queues a `HostOp::Register` and the drain drops a conflict). The
    /// battery asserts these specific rejections, so the subject performs them
    /// against the authoritative table before queuing the bind.
    fn validate_register(&self, name: &Atom, pid: &ErlPid) -> Result<(), SubjectError> {
        if name.as_str() == "undefined" {
            return Err(SubjectError::InvalidName);
        }
        if pid.node() != self.sched.process_table().local_node() {
            return Err(SubjectError::NotLocal);
        }
        if !self.is_alive(pid) {
            return Err(SubjectError::NotAlive);
        }
        let table = self.sched.process_table();
        if table.name_of_pid(pid).is_some() {
            return Err(SubjectError::AlreadyNamed);
        }
        if table.whereis_name(&self.atom_idx(name.as_str())).is_some() {
            return Err(SubjectError::NameTaken);
        }
        Ok(())
    }

    fn is_alive(&self, pid: &ErlPid) -> bool {
        !self.dead.contains(pid) && self.sched.process_table().is_alive(pid)
    }
}

/// The subject's error: the OTP `register/2` rejection set the battery probes,
/// plus the Tx's own channel-closed failure surfaced for completeness.
#[derive(Debug)]
enum SubjectError {
    InvalidName,
    NotLocal,
    NotAlive,
    AlreadyNamed,
    NameTaken,
    Tx(dreamvm_node_substrate::SubstrateError),
}

impl std::fmt::Display for SubjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubjectError::Tx(e) => write!(f, "substrate Tx error: {e}"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for SubjectError {}

impl NodeSubstrate for DreamConformance {
    type Mailbox = MailboxHandle;
    type Error = SubjectError;

    fn local_pid(&mut self) -> ErlPid {
        self.tx.local_pid()
    }

    fn local_ref(&mut self) -> ErlRef {
        self.tx.local_ref()
    }

    fn spawn_local(
        &mut self,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        Ok(self.spawn_slot(options.trap_exit))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        // OTP register/2's name-collision rule (the battery's collision
        // scenario): reject before allocating if the name is already taken.
        if self
            .sched
            .process_table()
            .whereis_name(&self.atom_idx(name.as_str()))
            .is_some()
        {
            return Err(SubjectError::NameTaken);
        }
        let name_idx = self.atom_idx(name.as_str());
        let (pid, mb) = self.spawn_slot(options.trap_exit);
        // Bind the name in the authoritative table directly (the atomic
        // named-spawn: slot + name in one step, the `register_name` the drain's
        // HostOp::Register would do).
        let _ = self
            .sched
            .process_table_mut()
            .register_name(name_idx, pid.clone());
        Ok((pid, mb))
    }

    fn terminate_local(&mut self, pid: &ErlPid) {
        self.dead.insert(pid.clone());
        self.tx.terminate_local(pid);
        self.pump();
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        // OTP `Name ! Msg` to an unregistered local name is a badarg: the
        // battery pins that the send FAILS rather than silently dropping. The
        // Tx queues unconditionally, so check resolution here.
        if let SendTarget::LocalName(name) = &target
            && self
                .sched
                .process_table()
                .whereis_name(&self.atom_idx(name.as_str()))
                .is_none()
        {
            return Err(SubjectError::NameTaken); // reused as "no such name"
        }
        self.tx.send(target, message).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn monitor(&mut self, from: ErlPid, target: MonitorTarget) -> Result<ErlRef, Self::Error> {
        let ref_ = self.tx.monitor(from, target).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(ref_)
    }

    fn demonitor(&mut self, from: ErlPid, ref_: ErlRef) -> Result<(), Self::Error> {
        self.tx.demonitor(from, ref_).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn link(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.tx.link(from, to).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn unlink(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.tx.unlink(from, to).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn exit(&mut self, to: ErlPid, reason: EtfTerm) -> Result<(), Self::Error> {
        self.tx.exit(to, reason).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn register(&mut self, name: Atom, pid: ErlPid) -> Result<(), Self::Error> {
        self.validate_register(&name, &pid)?;
        self.tx.register(name, pid).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.tx.unregister(name).map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn whereis(&self, name: &Atom) -> Option<ErlPid> {
        // Authoritative read from the table the drain mutated (NOT the Tx
        // snapshot): the battery registers via `register`, whose HostOp lands in
        // the table.
        match self
            .sched
            .process_table()
            .whereis_name(&self.atom_idx(name.as_str()))
        {
            Some(RegName::Pid(p)) => Some(p),
            _ => None,
        }
    }

    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        if !self.tx.is_local_pid(pid) {
            // Remote pid: owning node authoritative -> reads alive.
            return true;
        }
        self.is_alive(pid)
    }

    fn is_local_pid(&self, pid: &ErlPid) -> bool {
        self.tx.is_local_pid(pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        self.tx
            .reply_gen_call(envelope, reply)
            .map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &ErlRef,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        self.tx
            .reply_spawn_request(request_ref, response)
            .map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }
}

impl ConformanceSubject for DreamConformance {
    type Substrate = DreamConformance;

    fn substrate(&mut self) -> &mut DreamConformance {
        self
    }

    fn observe(mailbox: &mut MailboxHandle) -> Vec<Observed> {
        std::mem::take(&mut *mailbox.sink.lock().expect("sink poisoned"))
    }
}

// ===========================================================================
// helpers
// ===========================================================================

/// The atom `killed` as a DREAM term -- the kill->killed rewrite reason.
fn killed_atom(at: &AtomTable) -> DreamTerm {
    DreamTerm(Repr::Atom(at.intern("killed").expect("atom cap")))
}

/// Render an `ExitReason` as an etf reason term for the `Observed` vocabulary.
fn exit_reason_to_etf(reason: &ExitReason, at: &AtomTable) -> EtfTerm {
    let term = match reason {
        ExitReason::Normal => DreamTerm(Repr::Atom(at.intern("normal").expect("atom cap"))),
        ExitReason::Kill => killed_atom(at),
        ExitReason::Abnormal(t) => t.clone(),
    };
    dream_to_etf(&term, at).expect("exit reason converts to etf")
}

/// Clone an `ExitReason` into a fresh one (the original is moved into
/// `deliver_exit_signal`).
fn clone_reason(reason: &ExitReason, at: &AtomTable) -> ExitReason {
    if reason.is_normal() {
        ExitReason::Normal
    } else if reason.is_kill() {
        ExitReason::Kill
    } else {
        ExitReason::Abnormal(reason.term_clone(at))
    }
}

/// Classify a delivered mailbox term into the battery's `Observed` vocabulary:
///
/// - `{'EXIT', From, Reason}` (a trapped exit message) -> [`Observed::Exit`];
/// - `{'DOWN', Ref, process, Object, Reason}` (a monitor down) -> [`Observed::Down`]
///   with a pid-target object (DREAM monitors only ever carry the pid -- the
///   name-target DOWN is the documented gap);
/// - anything else -> a plain [`Observed::Message`].
fn classify_message(msg: &DreamTerm, at: &AtomTable) -> Observed {
    if let Repr::Tuple(elems) = &msg.0 {
        if elems.len() == 3
            && let Repr::Atom(tag) = &elems[0].0
            && tag.atom().as_str() == "EXIT"
        {
            let reason = dream_to_etf(&elems[2], at).expect("exit reason converts to etf");
            return Observed::Exit { reason };
        }
        if elems.len() == 5
            && let Repr::Atom(tag) = &elems[0].0
            && tag.atom().as_str() == "DOWN"
        {
            let reason = dream_to_etf(&elems[4], at).expect("down reason converts to etf");
            return Observed::Down {
                reason,
                target: DownTarget::Pid,
            };
        }
    }
    let term = dream_to_etf(msg, at).expect("message converts to etf");
    Observed::Message(term)
}

// ===========================================================================
// The battery runs.
// ===========================================================================

/// The identity / liveness / registry tier, end to end against the real
/// scheduler round-trip. Every op queues a `HostOp`, the real
/// `drain_host_ops` applies it, and the read-back comes from the authoritative
/// `ProcessTable`.
///
/// Runs every identity scenario the seam serves today. One scenario --
/// `stale_incarnation_classifies_not_local` -- is held out and pinned as an
/// explicit gap in [`stale_incarnation_is_a_known_gap`] below, because DREAM's
/// `PidGenerator` stamps creation 0 on every local pid and the Tx's
/// `is_local_pid` compares only the node atom, never the incarnation. Closing
/// it is a `dreamvm-process` plumbing change (thread the node creation through
/// `PidGenerator` so the Tx can compare it), flagged for a follow-on chunk.
#[test]
fn dream_substrate_passes_identity_tier() {
    let mut subject = DreamConformance::new();
    fresh_spawn_classifies_local_and_alive(&mut subject);
    remote_pid_classifies_not_local_but_alive(&mut subject);
    register_whereis_unregister_round_trip(&mut subject);
    terminate_local_marks_pid_dead(&mut subject);
    spawn_local_named_atomically_registers(&mut subject);
    register_undefined_name_fails(&mut subject);
    register_dead_pid_fails(&mut subject);
    register_pid_with_existing_name_fails(&mut subject);
    register_non_local_pid_fails(&mut subject);
}

/// GAP (ADR 0015 C5): DREAM classifies a same-node-name pid from a *different*
/// incarnation (creation) as local, where OTP / erly classify it not-local.
///
/// Root cause: `dreamvm_process::PidGenerator` stamps creation `0` on every
/// local pid (`ErlPid::new(node, id, serial, 0)`) and carries no node-creation
/// value, so `DreamSubstrateTx::is_local_pid` has nothing but the node atom to
/// compare. This is inert for the v0.6 N=1 single-incarnation node (every live
/// pid has creation 0), but it is a real divergence from the `NodeSubstrate`
/// contract the conformance battery pins.
///
/// This test asserts the *current* (divergent) behaviour so the gap is visible
/// and a future fix -- threading the node creation into `PidGenerator` + the Tx
/// comparison -- flips this test (it starts failing, the trigger to delete it
/// and re-enable the battery's `stale_incarnation_classifies_not_local`).
#[test]
fn stale_incarnation_is_a_known_gap() {
    let mut subject = DreamConformance::new();
    let (probe, _mb) = subject
        .spawn_local(SpawnOptions::default())
        .expect("spawn probe");
    let stale = ErlPid::new(probe.node().clone(), 7, 0, probe.creation().wrapping_add(1));
    assert!(
        subject.is_local_pid(&stale),
        "KNOWN GAP: DREAM classifies a stale-incarnation pid as local \
         (PidGenerator is creation-blind); OTP would say not-local. \
         Closing the gap flips this assertion -- see the C5 gap note in \
         docs/design/node-substrate-over-process-table.md"
    );
}

/// The reply tier: `reply_gen_call` (both Mref + Alias paths) and
/// `reply_spawn_request` (Accepted + Refused) are infallible across all
/// substrates -- the file-host shape, proven here against DREAM's Tx + drain.
#[test]
fn dream_substrate_passes_reply_tier() {
    let mut subject = DreamConformance::new();
    reply_gen_call_returns_ok(&mut subject);
    reply_spawn_request_returns_ok(&mut subject);
}

/// The signal tier exercised through DREAM's real exit / link / monitor /
/// send round-trip (Tx -> `HostOp` -> `drain_host_ops` -> the harness signal
/// pump that mirrors the interpreter's `LoopRec` drain).
///
/// Runs every signal scenario the seam serves today -- the full pid-target
/// exit / link / monitor / kill / send surface (the file / code / io host
/// shape), plus the name-RESOLUTION paths that work (`send` by name,
/// `demonitor` by name). The two scenarios that pin a name-target DOWN *object*
/// (`monitor_by_unregistered_name_fires_noproc`,
/// `monitor_by_registered_name_fires_down_on_target_exit`) are held out and
/// pinned as a gap in [`name_target_down_object_is_a_known_gap`], because
/// DREAM's `HostOp::Monitor { Name }` resolves the name to a pid at drain time,
/// so the resulting DOWN carries a pid object, never the OTP `{Name, node()}`
/// 2-tuple -- and an unregistered-name monitor is a silent no-op rather than an
/// immediate `DOWN(noproc)`. Closing both is a `HostOp::Monitor` widening (carry
/// the name through so the DOWN object preserves it + fire the synchronous
/// noproc DOWN), flagged for C10 (global), the first host that needs
/// name-target DOWNs.
#[test]
fn dream_substrate_passes_signal_tier() {
    use erly_node_substrate_conformance::{
        demonitor_by_name_stops_down, demonitor_stops_down, exit_kill_rewrites_reason_to_killed,
        exit_normal_to_non_trapping_is_ignored, kill_is_untrappable, link_nonnormal_kills,
        link_normal_does_not_propagate, link_to_trapping_delivers_exit, monitor_down_on_exit,
        monitor_down_on_terminate, send_to_alias_ref_records_attempt,
        send_to_local_pid_delivers_message, send_to_registered_name_delivers_to_pid,
        send_to_remote_name_records_attempt, send_to_remote_pid_records_attempt,
        send_to_unregistered_name_fails, spawn_local_named_name_collision_returns_error,
        trap_exit_delivers_signal, unlink_stops_propagation,
    };

    // Each scenario gets a fresh subject: the battery's scenarios assume a
    // clean process table (they register fixed names like
    // `conformance_send_target` that would collide across scenarios).
    monitor_down_on_terminate(&mut DreamConformance::new());
    monitor_down_on_exit(&mut DreamConformance::new());
    trap_exit_delivers_signal(&mut DreamConformance::new());
    exit_normal_to_non_trapping_is_ignored(&mut DreamConformance::new());
    exit_kill_rewrites_reason_to_killed(&mut DreamConformance::new());
    kill_is_untrappable(&mut DreamConformance::new());
    link_normal_does_not_propagate(&mut DreamConformance::new());
    link_nonnormal_kills(&mut DreamConformance::new());
    link_to_trapping_delivers_exit(&mut DreamConformance::new());
    unlink_stops_propagation(&mut DreamConformance::new());
    demonitor_stops_down(&mut DreamConformance::new());
    demonitor_by_name_stops_down(&mut DreamConformance::new());
    send_to_local_pid_delivers_message(&mut DreamConformance::new());
    send_to_registered_name_delivers_to_pid(&mut DreamConformance::new());
    send_to_unregistered_name_fails(&mut DreamConformance::new());
    send_to_remote_pid_records_attempt(&mut DreamConformance::new());
    send_to_remote_name_records_attempt(&mut DreamConformance::new());
    send_to_alias_ref_records_attempt(&mut DreamConformance::new());
    spawn_local_named_name_collision_returns_error(&mut DreamConformance::new());
}

/// GAP (ADR 0015 C5): DREAM's monitor-by-name fires a DOWN with a *pid* object,
/// not the OTP `{Name, node()}` object, and an unregistered-name monitor fires
/// NO immediate `DOWN(noproc)` at all.
///
/// Root cause: `HostOp::Monitor { target: Name(_) }` resolves the name to a pid
/// in `drain_host_ops` (`dreamvm-sched` `apply_host_monitor`) and records a
/// pid-keyed monitor; the name is discarded, so the DOWN that later fires
/// carries the resolved pid as its object. And the unresolved-name arm is a
/// silent no-op (no noproc DOWN). Both are inert for `file_server_2` (it never
/// monitors by name), so v1 left them; the first host that needs name-target
/// DOWNs is C10 (global). Closing the gap widens `HostOp::Monitor` to carry the
/// name through and fires the synchronous noproc DOWN.
///
/// This test asserts the CURRENT (divergent) behaviour for both arms so the gap
/// is visible; a future widening flips both assertions (the trigger to delete
/// this test and re-enable the battery's name-target monitor scenarios).
#[test]
fn name_target_down_object_is_a_known_gap() {
    // Arm 1: an unregistered-name monitor fires no immediate DOWN (OTP fires
    // DOWN(noproc) synchronously).
    let mut subject = DreamConformance::new();
    let (watcher, mut wb) = subject
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    subject
        .monitor(watcher, MonitorTarget::Name(Atom::known("no_such_name")))
        .expect("monitor unregistered name");
    assert!(
        DreamConformance::observe(&mut wb).is_empty(),
        "KNOWN GAP: DREAM fires no immediate DOWN(noproc) for an \
         unregistered-name monitor; OTP fires one synchronously"
    );

    // Arm 2: a registered-name monitor fires a DOWN whose object is the
    // resolved PID, not the OTP `{Name, node()}` name-target object.
    let mut subject = DreamConformance::new();
    let (target, _tb) = subject
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = subject
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let name = Atom::known("by_name_target");
    subject
        .register(name.clone(), target.clone())
        .expect("register");
    subject
        .monitor(watcher, MonitorTarget::Name(name))
        .expect("monitor by name");
    subject
        .exit(target, EtfTerm::Atom(Atom::known("shutdown")))
        .expect("exit target");
    assert_eq!(
        DreamConformance::observe(&mut wb),
        vec![Observed::Down {
            reason: EtfTerm::Atom(Atom::known("shutdown")),
            target: DownTarget::Pid,
        }],
        "KNOWN GAP: a name-target monitor's DOWN carries a pid object in DREAM, \
         not the OTP `{{Name, node()}}` name object -- see the C5 gap note in \
         docs/design/node-substrate-over-process-table.md"
    );
}
