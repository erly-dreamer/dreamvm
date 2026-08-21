//! Run DREAM's substrate through erly's shared `NodeSubstrate` conformance
//! suite.
//!
//! [`DreamConformance`] owns a real scheduler and a `DreamSubstrateTx` wired to
//! its host-effect channel. Mutations travel through the production `HostOp`
//! drain. Read-back uses authoritative resident operations, and a small signal
//! pump mirrors the interpreter work that a native test process cannot perform
//! for itself. This exercises identity, registration, replies, sends, links,
//! monitors, exits, and distributed spawn replies without substituting a fake
//! process runtime.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_ir::{AtomLowerer, lower};
use dreamvm_mailbox::RecvResult;
use dreamvm_node_substrate::DreamSubstrateTx;
use dreamvm_process::signal_queue::{MonitorObject, Signal, down_message_with_object};
use dreamvm_process::{ExitReason, ProcessStatus, RegName, SignalDispatch, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{
    AtomIndex, Pid as DreamPid, Ref as DreamRef, ReprView, Term as DreamTerm, VmIdentityDomain,
};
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
type LocalPidKey = (u32, u32);
type ObservationSink = Arc<Mutex<Vec<Observed>>>;
type TrackedSink = (DreamPid, ObservationSink);

// ===========================================================================
// The mailbox handle the battery holds + drains via `observe`.
// ===========================================================================

/// The `NodeSubstrate::Mailbox` the battery receives from `spawn_local` and
/// later drains with `ConformanceSubject::observe`.
///
/// A substrate process runs no bytecode, so nothing drives its signal queue
/// into its mailbox on its own. The harness's signal pump does that work through
/// scoped resident projections (which `observe` does not have) and mirrors each
/// resulting OTP-observable message into this shared sink. `observe` then
/// drains the sink -- it never needs resident authority, satisfying the battery's
/// `observe(&mut Mailbox)`-without-substrate-borrow contract.
#[derive(Clone)]
struct MailboxHandle {
    sink: Arc<Mutex<Vec<Observed>>>,
}

// ===========================================================================
// The conformance subject, driven end to end.
// ===========================================================================

/// A `NodeSubstrate` that drives DREAM's real `DreamSubstrateTx` + scheduler
/// `drain_host_ops` round-trip, presenting authoritative resident read-back to
/// the conformance battery.
struct DreamConformance {
    sched: Scheduler,
    tx: DreamSubstrateTx,
    /// The single VM authority shared by the scheduler, transmitter, and every
    /// retained local identity in this harness.
    identity_domain: VmIdentityDomain,
    /// Per-process observation sinks, keyed by pid. The signal pump appends to
    /// these; `observe` drains them.
    sinks: HashMap<LocalPidKey, TrackedSink>,
    /// Pids already torn down via `terminate_local` / a fatal exit, so a later
    /// `is_process_alive` reads false even after the slot is reaped.
    ///
    /// (The trap_exit decision is not tracked here: it is read live from the
    /// process's own `flags.trap_exit` in `deliver_exit_signal`, matching OTP's
    /// late flag read at the receiver's signal drain -- A.15.)
    dead: HashSet<LocalPidKey>,
}

impl DreamConformance {
    fn new() -> Self {
        let mut sched = named_scheduler();
        let identity_domain = sched.vm_identity_domain().clone();
        let host_pid = sched.test_admit_resident(SpawnOpts::default());
        let tx = DreamSubstrateTx::with_self_pid(
            sched.host_op_sender(),
            sched.arc_pid_gen(),
            sched.arc_atom_table(),
            host_pid,
        );
        Self {
            sched,
            tx,
            identity_domain,
            sinks: HashMap::new(),
            dead: HashSet::new(),
        }
    }

    fn atom_idx(&self, s: &str) -> AtomIndex {
        AtomIndex::pack(s.parse::<Atom>().expect("valid atom"), 0, 0)
    }

    fn pid_key(&self, pid: &DreamPid) -> Option<LocalPidKey> {
        pid.local_parts(&self.identity_domain)
    }

    /// Admit a real taskless resident and return its pid and mailbox
    /// handle. The transmitter only mints the identity; the production host
    /// runtime allocates the slot. The harness does both so monitor, send, and
    /// exit operations have a live target. The scheduler and transmitter share one
    /// `Arc<PidGenerator>`, so the
    /// admitted pid is as node-valid as a Tx mint -- `is_local_pid`
    /// accepts it.
    fn spawn_slot(&mut self, trap_exit: bool) -> (DreamPid, MailboxHandle) {
        let pid = self.sched.test_admit_resident(SpawnOpts::default());
        if trap_exit {
            self.sched
                .test_with_resident_mut_preserving_membership(&pid, |process| {
                    process.flags.trap_exit = true;
                })
                .expect("new conformance resident remains live");
        }
        let sink = Arc::new(Mutex::new(Vec::new()));
        let key = self
            .pid_key(&pid)
            .expect("a spawned conformance pid belongs to this VM");
        self.sinks.insert(key, (pid.clone(), sink.clone()));
        (pid, MailboxHandle { sink })
    }

    /// Run one scheduler slot (draining queued `HostOp`s through the resident
    /// owner) then pump every known process's signal queue into its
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
            let pids: Vec<DreamPid> = self.sinks.values().map(|(pid, _)| pid.clone()).collect();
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
    fn drain_one_process(&mut self, pid: &DreamPid) -> bool {
        let signal = self
            .sched
            .test_with_resident_mut_preserving_membership(pid, |process| process.next_signal())
            .flatten();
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
                object,
                reason,
            } => self.apply_down_signal(pid, ref_id, object, reason),
            Signal::Monitor {
                ref_id,
                by,
                registered_name,
            } => {
                self.sched
                    .test_with_resident_mut_preserving_membership(pid, |process| {
                        process.record_incoming_monitor(ref_id, by, registered_name);
                    });
            }
            Signal::Link { from } => {
                self.sched
                    .test_with_resident_mut_preserving_membership(pid, |process| {
                        process.rare_mut().links.insert(from);
                    });
            }
            // The remaining signal kinds (Unlink/UnlinkAck/SetGroupLeader/...)
            // are not exercised by the conformance battery; consume + ignore.
            _ => {}
        }
        true
    }

    /// Apply a queued `Signal::Exit` exactly as the interpreter would: read the
    /// receiver's current `trap_exit` flag and either kill (cascading DOWN/EXIT
    /// to its own observers/links via `exit_process`) or deliver an
    /// `{'EXIT', From, Reason}` message.
    fn apply_exit_signal(
        &mut self,
        pid: &DreamPid,
        from: DreamPid,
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
        if link_exit {
            let stale_link = self
                .sched
                .test_with_resident_mut_preserving_membership(pid, |process| {
                    !process.rare_mut().links.remove(&from)
                })
                .unwrap_or(true);
            if stale_link {
                // Stale link: no effect (interp `drain_signals` continue arm).
                return;
            }
        }
        let Some(died) = self
            .sched
            .test_with_resident_mut_rescheduled(pid, |process| {
                SignalDispatch::deliver_exit_signal(
                    process,
                    &from,
                    reason,
                    link_exit,
                    normal_kills,
                    &at,
                )
            })
        else {
            return;
        };
        if died {
            // The process is dying: record the kill it observed (the battery
            // normalizes a non-trapping process's own death as `Killed`), then
            // cascade DOWN to its monitors + EXIT to its links and reap the slot
            // -- exactly `exit_process`. Use the observer-visible
            // (kill->killed-rewritten) reason throughout.
            let reason_etf = exit_reason_to_etf(&cascade_reason, &at);
            self.record(pid, Observed::Killed { reason: reason_etf });
            self.dead.insert(
                self.pid_key(pid)
                    .expect("a dying conformance pid belongs to this VM"),
            );
            self.sched.terminate_process(pid, cascade_reason);
        } else {
            // Trapping process survived: the `{'EXIT', From, Reason}` message is
            // now in its mailbox; fold it into the sink as Observed::Exit.
            self.collect_mailbox_messages();
        }
    }

    /// Convert a queued `Signal::Down` into a `{'DOWN', ...}` mailbox message
    /// (gated on the monitor still being live) and record it as
    /// an `Observed::Down`.
    fn apply_down_signal(
        &mut self,
        pid: &DreamPid,
        ref_id: DreamRef,
        object: MonitorObject,
        reason: DreamTerm,
    ) {
        let at = self.sched.arc_atom_table();
        let still_subscribed = self
            .sched
            .test_with_resident(pid, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_out.contains_key(&ref_id))
            })
            .unwrap_or(false);
        if !still_subscribed {
            return;
        }
        let msg = down_message_with_object(&ref_id, object.into_term(), reason, &at);
        self.sched
            .test_with_resident_mut_preserving_membership(pid, |process| {
                process.push_with_token(msg, None);
                process.rare_mut().monitors_out.remove(&ref_id);
            });
        // The DOWN is now a mailbox message; `collect_mailbox_messages` folds it
        // into the sink as `Observed::Down` (classify recognizes the
        // `{'DOWN', Ref, process, Object, Reason}` shape). This arm handles the
        // Both pid and registered-name objects are carried explicitly by the
        // signal producer, so classification observes the original monitor
        // target without repeating a mutable name lookup.
        self.collect_mailbox_messages();
    }

    /// Fold any plain (non-system) mailbox messages and trapped `{'EXIT', ...}`
    /// messages that have arrived for every tracked process into its sink as
    /// `Observed::Message` / `Observed::Exit`.
    fn collect_mailbox_messages(&mut self) {
        let pids: Vec<DreamPid> = self.sinks.values().map(|(pid, _)| pid.clone()).collect();
        for pid in pids {
            loop {
                let msg = self
                    .sched
                    .test_with_resident_mut_preserving_membership(&pid, |process| {
                        match process.inbox.try_receive(|_| true) {
                            RecvResult::Consumed(term) => Some(term),
                            _ => None,
                        }
                    })
                    .flatten();
                let Some(msg) = msg else { break };
                let observed = classify_message(&msg);
                self.record(&pid, observed);
            }
        }
    }

    fn record(&self, pid: &DreamPid, observed: Observed) {
        if let Some((_, sink)) = self.pid_key(pid).and_then(|key| self.sinks.get(&key)) {
            sink.lock().expect("sink poisoned").push(observed);
        }
    }

    /// OTP-compatible `register/2` validation the bare push-only Tx does not do
    /// (the Tx queues a `HostOp::Register` and the drain drops a conflict). The
    /// battery asserts these specific rejections, so the subject performs them
    /// against authoritative scheduler state before queuing the bind.
    fn validate_register(&self, name: &Atom, pid: &DreamPid) -> Result<(), SubjectError> {
        if name.as_str() == "undefined" {
            return Err(SubjectError::InvalidName);
        }
        if pid.local_parts(&self.identity_domain).is_none() {
            return Err(SubjectError::NotLocal);
        }
        if !self.is_alive(pid) {
            return Err(SubjectError::NotAlive);
        }
        if self.sched.process_services().name_of_pid(pid).is_some() {
            return Err(SubjectError::AlreadyNamed);
        }
        let name_idx = self.atom_idx(name.as_str());
        if self
            .sched
            .process_services()
            .whereis_name(&name_idx)
            .is_some()
        {
            return Err(SubjectError::NameTaken);
        }
        Ok(())
    }

    fn is_alive(&self, pid: &DreamPid) -> bool {
        self.pid_key(pid)
            .is_some_and(|key| !self.dead.contains(&key) && self.sched.is_alive(pid))
    }

    /// Recover a retained local wrapper from the erly trait's projected value.
    ///
    /// This is an ownership lookup, not reclassification: only identities
    /// actually allocated and retained by this harness can regain VM authority.
    fn retained_local_pid(&self, pid: &ErlPid) -> Option<DreamPid> {
        self.sinks
            .values()
            .find_map(|(retained, _)| (retained.to_erly() == *pid).then(|| retained.clone()))
    }

    /// Record taskless processes the production scheduler reaped while it
    /// drained an exit signal.
    ///
    /// `run_one` now services lifecycle-only processes itself. That is the
    /// production behavior this harness should exercise, but it means the
    /// harness's later signal pump no longer sees the fatal signal from which
    /// it used to synthesize `Observed::Killed`. The initiating exit supplies
    /// the one reason shared by its link cascade, so reconcile only processes
    /// that were live before the operation and disappeared during the pump.
    fn record_taskless_deaths(&mut self, live_before: &[DreamPid], reason: EtfTerm) {
        for pid in live_before {
            let key = self
                .pid_key(pid)
                .expect("a tracked conformance pid belongs to this VM");
            if !self.dead.contains(&key) && !self.sched.is_alive(pid) {
                self.record(
                    pid,
                    Observed::Killed {
                        reason: reason.clone(),
                    },
                );
                self.dead.insert(key);
            }
        }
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
        let (pid, mailbox) = self.spawn_slot(options.trap_exit);
        Ok((pid.to_erly(), mailbox))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        // OTP register/2's name-collision rule (the battery's collision
        // scenario): reject before allocating if the name is already taken.
        let name_idx = self.atom_idx(name.as_str());
        if self
            .sched
            .process_services()
            .whereis_name(&name_idx)
            .is_some()
        {
            return Err(SubjectError::NameTaken);
        }
        let (pid, mb) = self.spawn_slot(options.trap_exit);
        // Bind the name through the authoritative registry (the atomic
        // named-spawn: slot + name in one step, the `register_name` the drain's
        // HostOp::Register would do).
        let _ = self.sched.register_name(name_idx, pid.clone());
        Ok((pid.to_erly(), mb))
    }

    fn terminate_local(&mut self, pid: &ErlPid) {
        if let Some(retained) = self.retained_local_pid(pid) {
            let key = self
                .pid_key(&retained)
                .expect("a retained conformance pid belongs to this VM");
            self.dead.insert(key);
        }
        self.tx.terminate_local(pid);
        self.pump();
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        // OTP `Name ! Msg` to an unregistered local name is a badarg: the
        // battery pins that the send fails rather than silently dropping. The
        // Tx queues unconditionally, so check resolution here.
        if let SendTarget::LocalName(name) = &target {
            let name_idx = self.atom_idx(name.as_str());
            if self
                .sched
                .process_services()
                .whereis_name(&name_idx)
                .is_none()
            {
                return Err(SubjectError::NameTaken); // reused as "no such name"
            }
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
        let live_before = self
            .sinks
            .values()
            .map(|(pid, _)| pid)
            .filter(|pid| self.is_alive(pid))
            .cloned()
            .collect::<Vec<_>>();
        let observed_reason = if reason == EtfTerm::Atom(Atom::known("kill")) {
            EtfTerm::Atom(Atom::known("killed"))
        } else {
            reason.clone()
        };
        self.tx.exit(to, reason).map_err(SubjectError::Tx)?;
        self.pump();
        self.record_taskless_deaths(&live_before, observed_reason);
        Ok(())
    }

    fn register(&mut self, name: Atom, pid: ErlPid) -> Result<(), Self::Error> {
        let retained = self
            .retained_local_pid(&pid)
            .ok_or(SubjectError::NotLocal)?;
        self.validate_register(&name, &retained)?;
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
        // Authoritative read from the registry the drain mutated (not the Tx
        // snapshot): the battery registers via `register`, whose HostOp lands in
        // the scheduler.
        let name_idx = self.atom_idx(name.as_str());
        match self.sched.process_services().whereis_name(&name_idx) {
            Some(RegName::Pid(p)) => Some(p.to_erly()),
            _ => None,
        }
    }

    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        if !self.tx.is_local_pid(pid) {
            // Remote pid: owning node authoritative -> reads alive.
            return true;
        }
        self.retained_local_pid(pid)
            .is_some_and(|retained| self.is_alive(&retained))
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
    dream_to_etf(&term).expect("exit reason converts to etf")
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
///   ([`DownTarget::Name`]); the name atom is preserved and the node half is
///   omitted because it is the subject's own node;
/// - anything else -> a plain [`Observed::Message`].
fn classify_message(msg: &DreamTerm) -> Observed {
    if let ReprView::Tuple(elems) = msg.view() {
        if elems.len() == 3
            && let ReprView::Atom(tag) = elems[0].view()
            && tag.atom().as_str() == "EXIT"
        {
            let reason = dream_to_etf(&elems[2]).expect("exit reason converts to etf");
            return Observed::Exit { reason };
        }
        if elems.len() == 5
            && let ReprView::Atom(tag) = elems[0].view()
            && tag.atom().as_str() == "DOWN"
        {
            let reason = dream_to_etf(&elems[4]).expect("down reason converts to etf");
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
    let term = dream_to_etf(msg).expect("message converts to etf");
    Observed::Message(term)
}

// ===========================================================================
// The battery runs.
// ===========================================================================

/// The identity / liveness / registry tier, end to end against the real
/// scheduler round-trip. Every op queues a `HostOp`, the scheduler applies it,
/// and read-back comes from authoritative ProcessState and ResidentStore
/// operations.
///
/// Runs every identity scenario the substrate serves, including
/// `stale_incarnation_classifies_not_local`: a same-node-name pid from a
/// different incarnation (creation) must classify as non-local. `PidGenerator`
/// stamps the live creation onto minted pids, and `is_local` compares both node
/// and creation -- OTP's `(sysname, creation)`
/// identity rule in `erl_node_tables.c`).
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
/// substrates. The file-host shape is proven here against DREAM's Tx and drain.
#[test]
fn dream_substrate_passes_reply_tier() {
    let mut subject = DreamConformance::new();
    reply_gen_call_returns_ok(&mut subject);
    reply_spawn_request_returns_ok(&mut subject);
}

/// The signal tier exercised through DREAM's real exit / link / monitor /
/// send round-trip (Tx -> `HostOp` -> scheduler drain -> the harness signal
/// pump that mirrors the interpreter's `LoopRec` drain).
///
/// Runs every signal scenario the substrate serves: the full pid-target exit /
/// link / monitor / kill / send surface (the file / code / io host shape), the
/// registered-name paths (`send` by name, `demonitor` by name), and the two
/// name-target `DOWN` object scenarios
/// (`monitor_by_unregistered_name_fires_noproc`,
/// `monitor_by_registered_name_fires_down_on_target_exit`). A host-driven
/// monitor-by-name records the registered name on the target
/// through the resident callback path, so the `DOWN` carries the OTP
/// `{Name, node()}` object. An unregistered name fires the synchronous
/// `DOWN(noproc)` through the same callback-backed authority.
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
    // clean resident registry (they register fixed names like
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
    // Name-target monitor DOWNs carry the OTP `{Name, node()}` object, and an
    // unregistered-name monitor fires a synchronous DOWN(noproc).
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

/// A name-target monitor's `DOWN` carries the OTP `{Name, node()}` object (not
/// the resolved pid), and an
/// unregistered-name monitor fires a synchronous `DOWN(noproc)`.
///
/// The host-driven monitor-by-name path records the registered name beside the
/// monitor through the current resident callback (`name_monitors_in`), so
/// the exit-walk delivers `{'DOWN', Ref, process, {Name, node()}, Reason}`; an
/// unregistered name takes the `Err` arm and the drain calls
/// `deliver_immediate_named_down`, which pushes the synchronous noproc DOWN with
/// the same `{Name, node()}` object. The battery's two name-target scenarios
/// (`monitor_by_unregistered_name_fires_noproc`,
/// `monitor_by_registered_name_fires_down_on_target_exit`) are re-enabled in
/// `dream_substrate_passes_signal_tier`; this test pins the same two arms
/// directly so both scheduler paths remain explicit.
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

// Distribution application-controller traffic uses ordinary substrate
// mechanisms: topology events, registered-name sends, mailbox delivery, and
// local identity. Keep that mapping explicit beside the focused scenario.

use dreamvm_resources::{DistEvent, DistInboxNodeDownCause};

/// Substrate mechanisms used by `dreamvm_dist_ac` for placement and
/// failover/takeover.
///
/// | dist_ac runtime primitive | substrate mechanism |
/// |---|---|
/// | `net_kernel:monitor_nodes(true)` (dist_ac.erl:181) | a `monitor_nodes`
/// |   subscription; nodeup/nodedown forwarded into the subscriber mailbox by
/// |   the scheduler's `apply_dist_events` -- the same
/// |   `Mailbox` the battery already drains via `observe`. |
/// | `{nodeup, Node}` / `{nodedown, Node}` delivery | `SubstrateEvent::NodeUp`
/// |   / `NodeDown` on the `NodeSubstrate::Mailbox` (erly `event.rs`), delivered as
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
/// The test below exercises node-up, node-down, and application-controller
/// reply delivery through these mechanisms.
const DIST_AC_SEAM_OPS: &[&str] = &[
    "monitor_nodes (nodeup/nodedown via apply_dist_events -> Mailbox)",
    "send(SendTarget::LocalName) (the ?AC reply)",
    "Mailbox observe (the dist_ac receive)",
    "local node identity (node()/is_local_pid)",
];

/// Drive a reduced `dist_ac` placement and failover exchange through the real
/// scheduler and resident owner.
///
/// The scenario is the dist_ac lifecycle reduced to its seam touches:
///
/// 1. A `dist_ac` surrogate process subscribes to `monitor_nodes` (the
///    `net_kernel:monitor_nodes(true)` of `dreamvm_dist_ac:init/1`).
/// 2. A peer joins: `apply_dist_events(NodeUp)` delivers `{nodeup, Node}` into
///    the dist_ac mailbox, triggering takeover handling.
/// 3. dist_ac makes its placement decision and replies to the
///    `application_controller` with `{ac_start_application_reply, App, start_it}`
///    via a registered-name send; the reply
///    lands in the real AC mailbox (authoritative read-back).
/// 4. The peer fails: `apply_dist_events(NodeDown)` delivers `{nodedown, Node}`
///    into the dist_ac mailbox -- the failover trigger
///    (`handle_info({nodedown, Node}, ...)`).
///
/// Each step asserts that the message arrived through the substrate boundary;
/// no step needs an operation outside [`DIST_AC_SEAM_OPS`].
#[test]
fn dist_ac_failover_takeover_rides_existing_seam_ops() {
    // Keep the structural mapping beside its operational proof.
    assert_eq!(
        DIST_AC_SEAM_OPS.len(),
        4,
        "the dist_ac release-handling path rides four existing seam mechanisms; \
         the mapping should name the four substrate mechanisms used by dist_ac"
    );

    let mut subject = DreamConformance::new();

    // (1) The dist_ac surrogate and the application_controller it replies to.
    // Both are ordinary substrate processes spawned with `spawn_local` and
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
    // `apply_dist_events` forwards nodeup/nodedown into its mailbox. Set it
    // directly through the authoritative resident projection -- the same state the
    // `monitor_nodes` BIF sets.
    let dist_ac_local = subject
        .retained_local_pid(&dist_ac)
        .expect("spawned dist_ac retains local VM authority");
    subject
        .sched
        .test_with_resident_mut_preserving_membership(&dist_ac_local, |process| {
            process
                .flags
                .monitor_nodes
                .push(dreamvm_process::MonitorNodesOpts::BARE);
        })
        .expect("dist_ac live");

    // (2) A peer joins. Drive the scheduler's nodeup forwarding path.
    let peer = "n2@127.0.0.1";
    subject.sched.apply_dist_events(vec![DistEvent::NodeUp {
        is_hidden: false,
        node: erly_symbols::NodeName::parse(peer).unwrap(),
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
         mailbox through node-up forwarding"
    );

    // (3) dist_ac replies to the AC with its placement decision using a
    // registered-name send (the `?AC ! {ac_start_application_reply,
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
         the registered-name send path"
    );

    // (4) The peer fails. Drive the scheduler's node-down forwarding path.
    // dist_ac holds no link/monitor to the peer (it only subscribes to
    // monitor_nodes), so the link/monitor vecs are empty -- the failover trigger
    // is the `{nodedown, Node}` subscriber message alone.
    subject.sched.apply_dist_events(vec![DistEvent::NodeDown {
        is_hidden: false,
        node: erly_symbols::NodeName::parse(peer).unwrap(),
        cause: DistInboxNodeDownCause::ConnectionClosed,
        notify_node_observers: true,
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
         mailbox through node-down forwarding"
    );
}

// ===========================================================================
// Every arrival kind uses the same `Process::wake_eligible()` predicate.
//
// Every resident arrival path uses `Process::wake_eligible()`. Missing a
// path leaves a waiting process parked indefinitely, so these tests fire each
// resident-reachable arrival kind at a freshly parked process and assert the
// `Waiting -> Runnable` transition and pending wakeup. The
// scheduler-loop arrival kinds (host replies, system_monitor) share the same
// predicate and are covered end-to-end by the battery above and the scheduler
// suite.
//
// `trap_wants_mailbox` is the reserved `NativeOutcome::AwaitMailbox` bit. It is
// set here to distinguish a mailbox-await trap, which wakes on arrivals, from
// a plain I/O trap, which does not.

fn named_scheduler() -> Scheduler {
    let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let domain = scheduler.vm_identity_domain();
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("fresh scheduler accepts a distribution incarnation");
    let mut reservation = dreamvm_term::NodeIdentityReservation::select(
        erly_symbols::NodeName::parse(NODE).expect("valid test node"),
        0,
    );
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("test node activation succeeds");
    drop(incarnation);
    scheduler
}

fn wake_test_scheduler() -> Scheduler {
    named_scheduler()
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Spawn a genuine BEAM resident and drive it to the receive wait used by the
/// wake tests. Queue membership is defined only for BEAM executions, so a
/// taskless lifecycle resident cannot stand in for this assertion.
fn spawn_waiting_beam(scheduler: &mut Scheduler) -> DreamPid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .expect("parse pinned-OTP waiting_suspend fixture");
    let module = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower pinned-OTP waiting_suspend fixture");
    let function_name = scheduler
        .atom_table()
        .intern("watched")
        .expect("intern waiter function");
    let pid = scheduler.spawn(
        module,
        EntryPoint {
            function: function_name,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    assert_eq!(
        scheduler.test_with_resident(&pid, |process| process.status.clone()),
        Some(ProcessStatus::Waiting),
        "the BEAM waiter must reach its receive before delivery"
    );
    pid
}

#[test]
fn wake_eligible_predicate_covers_waiting_and_reserved_mailbox_trap() {
    let mut sched = wake_test_scheduler();
    let pid = sched.test_admit_resident(SpawnOpts::default());

    let set = |sched: &mut Scheduler, status: ProcessStatus, bit: bool| {
        sched
            .test_with_resident_mut_rescheduled(&pid, |process| {
                process.status = status;
                process.trap_wants_mailbox = bit;
            })
            .expect("wake-test resident remains live");
    };

    // Only `Waiting` (any bit) and `TrapWaiting` with the reserved bit are
    // wake-eligible. A plain I/O `TrapWaiting` (bit clear) wakes only through
    // `resume_completed_traps`.
    set(&mut sched, ProcessStatus::Waiting, false);
    assert!(
        sched
            .test_with_resident(&pid, |process| process.wake_eligible())
            .unwrap(),
        "Waiting is eligible"
    );

    set(&mut sched, ProcessStatus::TrapWaiting, false);
    assert!(
        !sched
            .test_with_resident(&pid, |process| process.wake_eligible())
            .unwrap(),
        "a plain I/O trap must not be wake-eligible"
    );

    set(&mut sched, ProcessStatus::TrapWaiting, true);
    assert!(
        sched
            .test_with_resident(&pid, |process| process.wake_eligible())
            .unwrap(),
        "a mailbox-await trap (reserved AwaitMailbox bit) must be wake-eligible"
    );

    for s in [
        ProcessStatus::Created,
        ProcessStatus::Runnable,
        ProcessStatus::Running,
        ProcessStatus::Hibernated,
        ProcessStatus::Suspended,
    ] {
        set(&mut sched, s.clone(), false);
        assert!(
            !sched
                .test_with_resident(&pid, |process| process.wake_eligible())
                .unwrap(),
            "{s:?} must not be wake-eligible"
        );
    }
}

#[test]
fn send_wakes_a_waiting_process() {
    let mut sched = wake_test_scheduler();
    let pid = spawn_waiting_beam(&mut sched);

    // `deliver_external` is the canonical outside-the-slot delivery path (the
    // inbound-dist / timer-fire shape) and carries the wake gate.
    assert!(sched.test_with_resident_ops(|residents| {
        residents.deliver_external(&pid, DreamTerm::from(1_i64))
    }));

    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "a message must wake a Waiting receiver"
    );
    assert!(
        sched.has_runnable_work(),
        "the woken receiver must enter the Store run lane"
    );
}

#[test]
fn plain_trap_ignores_a_message_but_mailbox_trap_wakes() {
    let mut sched = wake_test_scheduler();
    let pid = spawn_waiting_beam(&mut sched);

    // Plain I/O trap: the message is delivered to the mailbox but the process
    // must not wake (only its trap future resumes it).
    sched
        .test_with_resident_mut_rescheduled(&pid, |process| {
            process.status = ProcessStatus::TrapWaiting;
        })
        .unwrap();
    assert!(sched.test_with_resident_ops(|residents| {
        residents.deliver_external(&pid, DreamTerm::from(1_i64))
    }));
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::TrapWaiting,
        "a plain I/O trap must not wake on a message"
    );
    assert!(
        !sched.has_runnable_work(),
        "a plain I/O trap must remain outside the Store run lane"
    );

    // Same process flagged as a mailbox-await trap (reserved AwaitMailbox):
    // the next message does wake it, proving the future path has no missed
    // gate.
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.trap_wants_mailbox = true;
        })
        .unwrap();
    assert!(sched.test_with_resident_ops(|residents| {
        residents.deliver_external(&pid, DreamTerm::from(2_i64))
    }));
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "a mailbox-await trap must wake on a message"
    );
    assert!(
        sched.has_runnable_work(),
        "the mailbox-await trap must enter the Store run lane"
    );
}

#[test]
fn receive_timeout_wakes_a_waiting_process() {
    let mut sched = wake_test_scheduler();
    let pid = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_rescheduled(&pid, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .unwrap();

    sched.test_arm_receive_timer(&pid, 100, 42);
    assert_eq!(
        sched.test_expire_timers(100),
        1,
        "the after-timer must fire"
    );

    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "a receive-after timeout must wake the Waiting process"
    );
    assert!(sched.test_pending_wakeup_nominations().contains(&pid));
}

#[test]
fn link_exit_wakes_a_waiting_trapping_process() {
    let mut sched = wake_test_scheduler();
    let observer = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());
    assert!(sched.test_with_resident_ops(|residents| residents.link(&observer, &target)));
    sched
        .test_with_resident_mut_rescheduled(&observer, |process| {
            process.flags.trap_exit = true;
            process.status = ProcessStatus::Waiting;
        })
        .unwrap();

    sched.terminate_process(&target, ExitReason::Abnormal(DreamTerm::from(7_i64)));

    assert_eq!(
        sched
            .test_with_resident(&observer, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "a link-EXIT must wake a Waiting trapping linker"
    );
}

#[test]
fn monitor_down_wakes_a_waiting_observer() {
    let mut sched = wake_test_scheduler();
    let observer = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());
    let monitor_ref = sched
        .vm_identity_domain()
        .mint_ref([1, 0, 0])
        .expect("valid monitor ref");
    sched
        .test_with_resident_ops(|residents| residents.monitor(&observer, &target, monitor_ref))
        .expect("monitor establishes");
    sched
        .test_with_resident_mut_rescheduled(&observer, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .unwrap();

    sched.terminate_process(&target, ExitReason::Abnormal(DreamTerm::from(9_i64)));

    assert_eq!(
        sched
            .test_with_resident(&observer, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "a monitor-DOWN must wake a Waiting observer"
    );
}
