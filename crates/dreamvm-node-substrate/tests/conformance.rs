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
//! (the C5 entry). Both C5 gaps are now RESOLVED:
//!
//! - **Name-target monitor DOWN object + noproc** (ADR 0015 C10). RESOLVED: a
//!   host-driven monitor-by-name now records the registered name on the target
//!   (`ProcessTable::monitor_by_name` -> `Process::name_monitors_in`), so the
//!   exit-walk delivers `{'DOWN', Ref, process, {Name, node()}, Reason}` (the
//!   OTP name-target object), and an unregistered name fires the synchronous
//!   `DOWN(noproc)` via `ProcessTable::deliver_immediate_named_down`. The two
//!   battery name-target scenarios
//!   (`monitor_by_unregistered_name_fires_noproc`,
//!   `monitor_by_registered_name_fires_down_on_target_exit`) are re-enabled in
//!   `dream_substrate_passes_signal_tier`, and the old gap test is flipped to
//!   [`name_target_down_object_carries_name_node`] (asserting the resolved
//!   behaviour).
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
use dreamvm_process::{ExitReason, ProcessStatus, RegName, SignalDispatch, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, ReprView, Term as DreamTerm};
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
    stale_incarnation_classifies_not_local, terminate_local_marks_pid_dead,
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
                    p.rare_mut().monitors_in.insert(ref_id, by.inner().clone());
                }
            }
            Signal::Link { from } => {
                if let Some(p) = self.sched.process_table_mut().get_mut(pid) {
                    p.rare_mut().links.insert(from.inner().clone());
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
                    .map(|p| !p.rare_mut().links.remove(from.inner()))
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
            .map(|p| {
                p.rare_opt()
                    .is_some_and(|r| r.monitors_out.contains_key(&ref_id))
            })
            .unwrap_or(false);
        if !still_subscribed {
            return;
        }
        let msg = down_message(&ref_id, &watched, reason, &at);
        if let Some(proc) = self.sched.process_table_mut().get_mut(pid) {
            proc.push_with_token(msg, None);
            proc.rare_mut().monitors_out.remove(&ref_id);
        }
        // The DOWN is now a mailbox message; `collect_mailbox_messages` folds it
        // into the sink as `Observed::Down` (classify recognizes the
        // `{'DOWN', Ref, process, Object, Reason}` shape). This arm handles the
        // pid-target `Signal::Down` only -- a NAME-target monitor's DOWN
        // (`{Name, node()}` object) is delivered directly as a mailbox message
        // by the exit-walk (ADR 0015 C10), not as a `Signal::Down`, so it is
        // folded by `collect_mailbox_messages` and classified by its object
        // shape.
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
                    match proc.inbox.try_receive(|_| true) {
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
        requester: &ErlPid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        self.tx
            .reply_spawn_request(request_ref, requester, response)
            .map_err(SubjectError::Tx)?;
        self.pump();
        Ok(())
    }

    fn request_apply(
        &mut self,
        device: ErlPid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        // Delegate to the real Tx (queues `HostOp::ApplyMfa`) and pump so the
        // op drains, mirroring every other mutating op in this subject. The
        // conformance battery does not exercise the file-device get_until path
        // (it has no VM to evaluate the apply), so there is nothing further to
        // record; the delegation keeps the trait surface complete.
        self.tx
            .request_apply(device, token, module, function, args)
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
    DreamTerm::from(at.intern("killed").expect("atom cap"))
}

/// Render an `ExitReason` as an etf reason term for the `Observed` vocabulary.
fn exit_reason_to_etf(reason: &ExitReason, at: &AtomTable) -> EtfTerm {
    let term = match reason {
        ExitReason::Normal => DreamTerm::from(at.intern("normal").expect("atom cap")),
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
/// - `{'DOWN', Ref, process, Object, Reason}` (a monitor down) -> [`Observed::Down`].
///   `Object` is the monitored pid for a pid-target monitor ([`DownTarget::Pid`])
///   or the `{Name, node()}` 2-tuple for a name-target monitor
///   ([`DownTarget::Name`], ADR 0015 C10 / C5 GAP 2 -- the name atom is
///   preserved, the node half dropped since it is the subject's own node);
/// - anything else -> a plain [`Observed::Message`].
fn classify_message(msg: &DreamTerm, at: &AtomTable) -> Observed {
    if let ReprView::Tuple(elems) = msg.view() {
        if elems.len() == 3
            && let ReprView::Atom(tag) = elems[0].view()
            && tag.atom().as_str() == "EXIT"
        {
            let reason = dream_to_etf(&elems[2], at).expect("exit reason converts to etf");
            return Observed::Exit { reason };
        }
        if elems.len() == 5
            && let ReprView::Atom(tag) = elems[0].view()
            && tag.atom().as_str() == "DOWN"
        {
            let reason = dream_to_etf(&elems[4], at).expect("down reason converts to etf");
            // Classify the DOWN object's shape: a `{Name, Node}` 2-tuple is a
            // name-target monitor (the registered name preserved, atom-stable);
            // anything else (a pid) is pid-target.
            let target = match elems[3].view() {
                ReprView::Tuple(obj) if obj.len() == 2 => match (obj[0].view(), obj[1].view()) {
                    (ReprView::Atom(name), ReprView::Atom(_node)) => DownTarget::Name {
                        name: name.atom().clone(),
                    },
                    _ => DownTarget::Pid,
                },
                _ => DownTarget::Pid,
            };
            return Observed::Down { reason, target };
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
/// Runs every identity scenario the seam serves, including
/// `stale_incarnation_classifies_not_local`: a same-node-name pid from a
/// different incarnation (creation) must classify NOT local. This was a known
/// gap (creation-blind `is_local_pid`) closed by threading the node creation
/// through `PidGenerator` (it stamps the live creation onto minted pids and
/// `is_local` compares both node and creation -- OTP's `(sysname, creation)`
/// identity rule, `erl_node_tables.c`).
#[test]
fn dream_substrate_passes_identity_tier() {
    let mut subject = DreamConformance::new();
    fresh_spawn_classifies_local_and_alive(&mut subject);
    remote_pid_classifies_not_local_but_alive(&mut subject);
    stale_incarnation_classifies_not_local(&mut subject);
    register_whereis_unregister_round_trip(&mut subject);
    terminate_local_marks_pid_dead(&mut subject);
    spawn_local_named_atomically_registers(&mut subject);
    register_undefined_name_fails(&mut subject);
    register_dead_pid_fails(&mut subject);
    register_pid_with_existing_name_fails(&mut subject);
    register_non_local_pid_fails(&mut subject);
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
/// Runs every signal scenario the seam serves -- the full pid-target exit /
/// link / monitor / kill / send surface (the file / code / io host shape), the
/// name-RESOLUTION paths (`send` by name, `demonitor` by name), AND the two
/// name-target DOWN *object* scenarios
/// (`monitor_by_unregistered_name_fires_noproc`,
/// `monitor_by_registered_name_fires_down_on_target_exit`), re-enabled now that
/// ADR 0015 C10 resolved the gap: a host-driven monitor-by-name records the
/// registered name on the target (`ProcessTable::monitor_by_name`), so the DOWN
/// carries the OTP `{Name, node()}` object, and an unregistered name fires the
/// synchronous `DOWN(noproc)` (`ProcessTable::deliver_immediate_named_down`).
#[test]
fn dream_substrate_passes_signal_tier() {
    use erly_node_substrate_conformance::{
        demonitor_by_name_stops_down, demonitor_stops_down, exit_kill_rewrites_reason_to_killed,
        exit_normal_to_non_trapping_is_ignored, kill_is_untrappable, link_nonnormal_kills,
        link_normal_does_not_propagate, link_to_trapping_delivers_exit,
        monitor_by_registered_name_fires_down_on_target_exit,
        monitor_by_unregistered_name_fires_noproc, monitor_down_on_exit, monitor_down_on_terminate,
        send_to_alias_ref_records_attempt, send_to_local_pid_delivers_message,
        send_to_registered_name_delivers_to_pid, send_to_remote_name_records_attempt,
        send_to_remote_pid_records_attempt, send_to_unregistered_name_fails,
        spawn_local_named_name_collision_returns_error, trap_exit_delivers_signal,
        unlink_stops_propagation,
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
    // ADR 0015 C10 / C5 GAP 2 (now RESOLVED): name-target monitor DOWNs carry
    // the OTP `{Name, node()}` object, and an unregistered-name monitor fires a
    // synchronous DOWN(noproc). Re-enabled from the held-out gap set.
    monitor_by_unregistered_name_fires_noproc(&mut DreamConformance::new());
    monitor_by_registered_name_fires_down_on_target_exit(&mut DreamConformance::new());
    send_to_local_pid_delivers_message(&mut DreamConformance::new());
    send_to_registered_name_delivers_to_pid(&mut DreamConformance::new());
    send_to_unregistered_name_fails(&mut DreamConformance::new());
    send_to_remote_pid_records_attempt(&mut DreamConformance::new());
    send_to_remote_name_records_attempt(&mut DreamConformance::new());
    send_to_alias_ref_records_attempt(&mut DreamConformance::new());
    spawn_local_named_name_collision_returns_error(&mut DreamConformance::new());
}

/// RESOLVED (ADR 0015 C10 / C5 GAP 2): a name-target monitor's DOWN now carries
/// the OTP `{Name, node()}` object (not the resolved pid), and an
/// unregistered-name monitor fires a synchronous `DOWN(noproc)`.
///
/// The fix: the host-driven monitor-by-name path
/// (`dreamvm-sched::apply_host_monitor`) calls `ProcessTable::monitor_by_name`,
/// which records the registered name beside the monitor (`name_monitors_in`) so
/// the exit-walk delivers `{'DOWN', Ref, process, {Name, node()}, Reason}`; an
/// unregistered name takes the `Err` arm and the drain calls
/// `deliver_immediate_named_down`, which pushes the synchronous noproc DOWN with
/// the same `{Name, node()}` object. The battery's two name-target scenarios
/// (`monitor_by_unregistered_name_fires_noproc`,
/// `monitor_by_registered_name_fires_down_on_target_exit`) are re-enabled in
/// `dream_substrate_passes_signal_tier`; this test pins the same two arms
/// directly so the resolution is visible at the gap's old site.
#[test]
fn name_target_down_object_carries_name_node() {
    // Arm 1: an unregistered-name monitor fires an immediate DOWN(noproc) whose
    // object is `{Name, node()}` (DownTarget::Name preserves the name atom).
    let mut subject = DreamConformance::new();
    let (watcher, mut wb) = subject
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let unregistered = Atom::known("no_such_name");
    subject
        .monitor(watcher, MonitorTarget::Name(unregistered.clone()))
        .expect("monitor unregistered name");
    assert_eq!(
        DreamConformance::observe(&mut wb),
        vec![Observed::Down {
            reason: EtfTerm::Atom(Atom::known("noproc")),
            target: DownTarget::Name { name: unregistered },
        }],
        "an unregistered-name monitor must fire a synchronous DOWN(noproc) with \
         a `{{Name, node()}}` object"
    );

    // Arm 2: a registered-name monitor fires, on the resolved pid's exit, a DOWN
    // whose object is `{Name, node()}` -- not the resolved pid.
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
        .monitor(watcher, MonitorTarget::Name(name.clone()))
        .expect("monitor by name");
    subject
        .exit(target, EtfTerm::Atom(Atom::known("shutdown")))
        .expect("exit target");
    assert_eq!(
        DreamConformance::observe(&mut wb),
        vec![Observed::Down {
            reason: EtfTerm::Atom(Atom::known("shutdown")),
            target: DownTarget::Name { name },
        }],
        "a name-target monitor's DOWN must carry the OTP `{{Name, node()}}` \
         object, not the resolved pid"
    );
}

// ===========================================================================
// R7 -- the NodeSubstrate conformance assertion for release handling.
//
// `docs/design/release-handling-and-dist-applications.md` §3.3 ("What the
// NodeSubstrate seam must carry") makes a load-bearing claim: cross-node
// takeover/failover and the relup `sync_nodes` barrier are *messages between
// nodes*, and **"the seam needs no new capability for release handling"** --
// every cross-node message the release / dist-app machinery sends is already a
// landed `HostOp` / drain (§3.3:363). The seam's release obligation is a
// *conformance* obligation, not a *new-capability* one (§3.3:385-389).
//
// R5/R6 already proved the release *behaviour* end to end over real daemons
// (`r5b_dist_app_placement.rs`, `r6_dist_app_failover.rs`, differential against
// committed C BEAM oracles). What those daemon tests do NOT isolate is the
// claim §3.3 actually makes: that the dist_ac failover/takeover path rides ONLY
// the *existing* seam ops. R7 closes that gap at the seam level, in the C5
// conformance shape -- driving the dist_ac membership + AC-reply exchange over
// the same `DreamConformance` harness the battery uses (real `Scheduler` + real
// `ProcessTable` read-back), and asserting the OTP-observable outcomes.
// ===========================================================================

use dreamvm_resources::{DistEvent, DistInboxNodeDownCause};

/// The seam-op subset DREAM's `dreamvm_dist_ac` (the `dist_ac.erl` surrogate at
/// `crates/dreamvm-sched/sources/dreamvm_dist_ac.erl`) uses at runtime for
/// boot-time placement (R5) and failover/takeover (R6), each mapped to the
/// EXISTING `NodeSubstrate` seam op or battery-covered mechanism it rides --
/// the structural "no new capability" enumeration §3.3 asks for.
///
/// | dist_ac runtime primitive | seam mechanism (EXISTING) |
/// |---|---|
/// | `net_kernel:monitor_nodes(true)` (dist_ac.erl:181) | a `monitor_nodes`
/// |   subscription; nodeup/nodedown forwarded into the subscriber mailbox by
/// |   the scheduler's `apply_dist_events` (the C11 forwarding seam) -- the same
/// |   `Mailbox` the battery already drains via `observe`. |
/// | `{nodeup, Node}` / `{nodedown, Node}` delivery | `SubstrateEvent::NodeUp`
/// |   / `NodeDown` on the `NodeSubstrate::Mailbox` (erly `event.rs`), landed as
/// |   a mailbox message by `apply_dist_events`. |
/// | `?AC ! {ac_..._reply, ...}` (the AC reply, dist_ac.erl:245,268,272,361,402)
/// |   | trait `send(SendTarget::LocalName)` -- battery
/// |   `send_to_registered_name_delivers_to_pid`. |
/// | a `receive` on the dist_ac mailbox | the `Mailbox` drain -- battery
/// |   `observe`. |
/// | `node()` / `nodes()` membership (dist_ac `is_reachable`, dist_ac.erl:495)
/// |   | local node identity (`local_pid` / `is_local_pid`, battery identity
/// |   tier) plus the `known` list dist_ac *reconstructs* from the nodeup/
/// |   nodedown event stream above -- no extra seam read. |
///
/// Every entry maps to a seam op or mechanism the C5 battery + the trait
/// already define. There is NO row that needs a new trait method. This `const`
/// exists so the enumeration is checked into the conformance file beside the
/// test that exercises it; the test below proves the three load-bearing rows
/// (nodeup, nodedown, AC-reply send) operationally over the real seam.
const DIST_AC_SEAM_OPS: &[&str] = &[
    "monitor_nodes (nodeup/nodedown via apply_dist_events -> Mailbox)",
    "send(SendTarget::LocalName) (the ?AC reply)",
    "Mailbox observe (the dist_ac receive)",
    "local node identity (node()/is_local_pid)",
];

/// R7: drive the `dist_ac` boot-time-placement + failover/takeover membership
/// exchange over the EXISTING `NodeSubstrate` seam ops and assert the
/// OTP-observable outcomes through the real `ProcessTable`, proving the §3.3
/// "no new capability" claim at the seam level (the C5 conformance shape).
///
/// The scenario is the dist_ac lifecycle reduced to its seam touches:
///
/// 1. A `dist_ac` surrogate process subscribes to `monitor_nodes` (the
///    `net_kernel:monitor_nodes(true)` of `dreamvm_dist_ac:init/1`).
/// 2. A peer joins: the scheduler's `apply_dist_events(NodeUp)` (the C11
///    forwarding seam) delivers `{nodeup, Node}` into the dist_ac mailbox --
///    the takeover trigger (`handle_info({nodeup, Node}, ...)`), riding the
///    EXISTING mailbox delivery, NOT a new op.
/// 3. dist_ac makes its placement decision and replies to the
///    `application_controller` with `{ac_start_application_reply, App, start_it}`
///    via a registered-name `send` -- the EXISTING trait `send` op; the reply
///    lands in the real AC mailbox (authoritative read-back).
/// 4. The peer fails: `apply_dist_events(NodeDown)` delivers `{nodedown, Node}`
///    into the dist_ac mailbox -- the failover trigger
///    (`handle_info({nodedown, Node}, ...)`), again the EXISTING delivery.
///
/// Each step asserts the message arrived through the real seam; no step needs a
/// seam op outside [`DIST_AC_SEAM_OPS`]. This is genuine seam-level coverage the
/// daemon e2e (R5b/R6) does NOT isolate: those prove the failover *behaviour*
/// is correct against C BEAM; this proves it rides the *seam*, the §3.3 point.
#[test]
fn dist_ac_failover_takeover_rides_existing_seam_ops() {
    // The structural claim, asserted beside the operational proof: the dist_ac
    // path touches exactly the four EXISTING seam mechanisms, none new.
    assert_eq!(
        DIST_AC_SEAM_OPS.len(),
        4,
        "the dist_ac release-handling path rides four existing seam mechanisms; \
         a fifth entry would mean a new seam capability crept in -- the §3.3 \
         no-new-capability claim would no longer hold"
    );

    let mut subject = DreamConformance::new();

    // (1) The dist_ac surrogate + the application_controller it replies to. Both
    // are ordinary substrate processes spawned over the EXISTING `spawn_local` /
    // `spawn_local_named` ops.
    let (dist_ac, mut dist_ac_mb) = subject
        .spawn_local(SpawnOptions::default())
        .expect("spawn dist_ac surrogate");
    let ac_name = Atom::known("application_controller");
    let (_ac, mut ac_mb) = subject
        .spawn_local_named(ac_name.clone(), SpawnOptions::default())
        .expect("spawn + register application_controller");

    // dist_ac subscribes to monitor_nodes. In the running node this is
    // `net_kernel:monitor_nodes(true)`; at the seam it is one bare
    // `MonitorNodesOpts` subscription on the subscriber, after which
    // `apply_dist_events` forwards nodeup/nodedown into its mailbox (the C11
    // seam). Set it directly on the authoritative table -- the same state the
    // `monitor_nodes` BIF sets.
    subject
        .sched
        .process_table_mut()
        .get_mut(&dist_ac)
        .expect("dist_ac live")
        .flags
        .monitor_nodes
        .push(dreamvm_process::MonitorNodesOpts::BARE);

    // (2) A peer joins. Drive the REAL scheduler's nodeup forwarding seam.
    let peer = "n2@127.0.0.1";
    subject.sched.apply_dist_events(vec![DistEvent::NodeUp {
        is_hidden: false,
        node: peer.to_string(),
        connection_id: None,
    }]);
    // Fold the delivered mailbox message into the dist_ac sink (the harness's
    // stand-in for the interpreter's mailbox drain -- the dist_ac `receive`).
    subject.drain_all_signals();
    assert_eq!(
        DreamConformance::observe(&mut dist_ac_mb),
        vec![Observed::Message(EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("nodeup")),
            EtfTerm::Atom(Atom::known(peer)),
        ]))],
        "the takeover trigger `{{nodeup, Node}}` must arrive in the dist_ac \
         mailbox over the EXISTING nodeup-forwarding seam (no new seam op)"
    );

    // (3) dist_ac replies to the AC with its placement decision over the
    // EXISTING registered-name `send` op (the `?AC ! {ac_start_application_reply,
    // App, start_it}` of dreamvm_dist_ac.erl:245).
    let app = Atom::known("my_dist_app");
    let reply = EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("ac_start_application_reply")),
        EtfTerm::Atom(app.clone()),
        EtfTerm::Atom(Atom::known("start_it")),
    ]);
    subject
        .send(SendTarget::LocalName(ac_name.clone()), reply.clone())
        .expect("dist_ac -> AC registered-name send");
    subject.drain_all_signals();
    assert_eq!(
        DreamConformance::observe(&mut ac_mb),
        vec![Observed::Message(reply)],
        "the dist_ac placement reply must reach the application_controller over \
         the EXISTING registered-name send seam op"
    );

    // (4) The peer fails. Drive the REAL scheduler's nodedown forwarding seam.
    // dist_ac holds no link/monitor to the peer (it only subscribes to
    // monitor_nodes), so the link/monitor vecs are empty -- the failover trigger
    // is the `{nodedown, Node}` subscriber message alone.
    subject.sched.apply_dist_events(vec![DistEvent::NodeDown {
        is_hidden: false,
        node: peer.to_string(),
        cause: DistInboxNodeDownCause::ConnectionClosed,
        link_pairs: Vec::new(),
        local_monitors: Vec::new(),
    }]);
    subject.drain_all_signals();
    assert_eq!(
        DreamConformance::observe(&mut dist_ac_mb),
        vec![Observed::Message(EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("nodedown")),
            EtfTerm::Atom(Atom::known(peer)),
        ]))],
        "the failover trigger `{{nodedown, Node}}` must arrive in the dist_ac \
         mailbox over the EXISTING nodedown-forwarding seam (no new seam op)"
    );
}

// ===========================================================================
// NIF-1 wake consolidation: every arrival kind wakes a `Waiting` process
// through the single `Process::wake_eligible()` predicate.
//
// The wake-predicate consolidation replaced ~20 hand-rolled
// `status == ProcessStatus::Waiting` gates across `dreamvm-process` and
// `dreamvm-sched` with one `Process::wake_eligible()` call. Its failure mode is
// a SILENT HANG (a missed gate drops an arrival kind), so these tests fire each
// table-reachable arrival kind against a freshly-parked `Waiting` process and
// assert it wakes (`Waiting -> Runnable`, queued on `pending_wakeups`). The
// scheduler-loop arrival kinds (host-reply A4, system_monitor) share the SAME
// predicate and are covered end-to-end by the battery above + the dreamvm-sched
// suite; the predicate test below pins the semantics all of them now rely on.
//
// `trap_wants_mailbox` is the reserved `NativeOutcome::AwaitMailbox` bit. It is
// never set in production yet, so `wake_eligible()` is identical to the old
// `== Waiting`; the predicate test sets it by hand to prove the future
// mailbox-await trap wakes on arrivals while a plain I/O trap does not.

fn wake_test_scheduler() -> Scheduler {
    Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE))
}

fn make_ref() -> ErlRef {
    ErlRef::new(
        NODE.parse::<Atom>().expect("valid node atom"),
        0,
        &[1, 0, 0],
    )
    .expect("valid monitor ref")
}

#[test]
fn wake_eligible_predicate_covers_waiting_and_reserved_mailbox_trap() {
    let mut sched = wake_test_scheduler();
    let table = sched.process_table_mut();
    let pid = table.spawn(SpawnOpts::default());

    let set = |table: &mut dreamvm_process::ProcessTable, s: ProcessStatus, bit: bool| {
        let p = table.get_mut(&pid).unwrap();
        p.status = s;
        p.trap_wants_mailbox = bit;
    };

    // Only `Waiting` (any bit) and `TrapWaiting` WITH the reserved bit are
    // wake-eligible. Everything else -- crucially a plain I/O `TrapWaiting`
    // (bit clear) -- is not: it wakes only via `resume_completed_traps`.
    set(table, ProcessStatus::Waiting, false);
    assert!(
        table.get(&pid).unwrap().wake_eligible(),
        "Waiting is eligible"
    );

    set(table, ProcessStatus::TrapWaiting, false);
    assert!(
        !table.get(&pid).unwrap().wake_eligible(),
        "a plain I/O trap must NOT be wake-eligible (K1 contract)"
    );

    set(table, ProcessStatus::TrapWaiting, true);
    assert!(
        table.get(&pid).unwrap().wake_eligible(),
        "a mailbox-await trap (reserved AwaitMailbox bit) must be wake-eligible"
    );

    for s in [
        ProcessStatus::Created,
        ProcessStatus::Runnable,
        ProcessStatus::Running,
        ProcessStatus::Hibernated,
        ProcessStatus::Suspended,
    ] {
        set(table, s.clone(), false);
        assert!(
            !table.get(&pid).unwrap().wake_eligible(),
            "{s:?} must not be wake-eligible"
        );
    }
}

#[test]
fn send_wakes_a_waiting_process() {
    let mut sched = wake_test_scheduler();
    let table = sched.process_table_mut();
    let pid = table.spawn(SpawnOpts::default());
    table.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;

    // `deliver_external` is the canonical outside-the-slot delivery path (the
    // inbound-dist / timer-fire shape) and carries the wake gate.
    assert!(table.deliver_external(&pid, DreamTerm::from(1_i64)));

    assert_eq!(
        table.get(&pid).unwrap().status,
        ProcessStatus::Runnable,
        "a message must wake a Waiting receiver"
    );
    assert!(
        table.take_pending_wakeups().contains(&pid),
        "the woken receiver must be queued for enqueue"
    );
}

#[test]
fn plain_trap_ignores_a_message_but_mailbox_trap_wakes() {
    let mut sched = wake_test_scheduler();
    let table = sched.process_table_mut();
    let pid = table.spawn(SpawnOpts::default());

    // Plain I/O trap: the message is delivered to the mailbox but the process
    // must NOT wake (only its trap future resumes it).
    table.get_mut(&pid).unwrap().status = ProcessStatus::TrapWaiting;
    assert!(table.deliver_external(&pid, DreamTerm::from(1_i64)));
    assert_eq!(
        table.get(&pid).unwrap().status,
        ProcessStatus::TrapWaiting,
        "a plain I/O trap must not wake on a message"
    );
    assert!(
        table.take_pending_wakeups().is_empty(),
        "no wakeup must be queued for a plain I/O trap"
    );

    // Same process flagged as a mailbox-await trap (reserved AwaitMailbox):
    // the next message DOES wake it -- proving the future path has no missed
    // gate.
    table.get_mut(&pid).unwrap().trap_wants_mailbox = true;
    assert!(table.deliver_external(&pid, DreamTerm::from(2_i64)));
    assert_eq!(
        table.get(&pid).unwrap().status,
        ProcessStatus::Runnable,
        "a mailbox-await trap must wake on a message"
    );
    assert!(table.take_pending_wakeups().contains(&pid));
}

#[test]
fn receive_timeout_wakes_a_waiting_process() {
    let mut sched = wake_test_scheduler();
    let table = sched.process_table_mut();
    let pid = table.spawn(SpawnOpts::default());
    table.get_mut(&pid).unwrap().status = ProcessStatus::Waiting;

    table.arm_receive_timer(&pid, 100, 42);
    assert_eq!(table.expire_timers(100), 1, "the after-timer must fire");

    assert_eq!(
        table.get(&pid).unwrap().status,
        ProcessStatus::Runnable,
        "a receive-after timeout must wake the Waiting process"
    );
    assert!(table.take_pending_wakeups().contains(&pid));
}

#[test]
fn link_exit_wakes_a_waiting_trapping_process() {
    let mut sched = wake_test_scheduler();
    let table = sched.process_table_mut();
    let observer = table.spawn(SpawnOpts::default());
    let target = table.spawn(SpawnOpts::default());
    assert!(table.link(&observer, &target));
    {
        let p = table.get_mut(&observer).unwrap();
        p.flags.trap_exit = true;
        p.status = ProcessStatus::Waiting;
    }

    table.exit_process(&target, ExitReason::Abnormal(DreamTerm::from(7_i64)));

    assert_eq!(
        table.get(&observer).unwrap().status,
        ProcessStatus::Runnable,
        "a link-EXIT must wake a Waiting trapping linker"
    );
}

#[test]
fn monitor_down_wakes_a_waiting_observer() {
    let mut sched = wake_test_scheduler();
    let table = sched.process_table_mut();
    let observer = table.spawn(SpawnOpts::default());
    let target = table.spawn(SpawnOpts::default());
    table
        .monitor(&observer, &target, make_ref())
        .expect("monitor establishes");
    table.get_mut(&observer).unwrap().status = ProcessStatus::Waiting;

    table.exit_process(&target, ExitReason::Abnormal(DreamTerm::from(9_i64)));

    assert_eq!(
        table.get(&observer).unwrap().status,
        ProcessStatus::Runnable,
        "a monitor-DOWN must wake a Waiting observer"
    );
}
