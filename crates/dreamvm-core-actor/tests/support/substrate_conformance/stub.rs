//! [`StubSubstrate`]: an in-memory `NodeSubstrate` impl with no real
//! I/O, used as the reference test double.
//!
//! It keeps an in-memory process table (a pid allocator counter, a
//! live-pid set, and a name-to-pid map), a monitor table (`monitor`
//! records, `demonitor` releases), and records every outbound
//! operation (sends, gen_call replies, terminations) in a queue the
//! test can assert on. That is enough to prove the host called the
//! substrate's ops, that `terminate_local` actually frees the
//! process slot, and that a host released the monitors it took; real
//! delivery is exercised by the node crates' own test suites.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use dreamvm_core_actor::substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse, TimerError,
};
use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use super::{ConformanceSubject, Observed};

/// The stub's typed error.
///
/// Every variant is a registry rule mirror; the stub's other ops are
/// recorded no-ops that never fail.
#[derive(Debug)]
pub enum StubError {
    /// A name was already registered to another pid.
    NameAlreadyRegistered(Atom),
    /// Tried to register the `undefined` atom as a name (OTP `register.c`
    /// `erts_register_name`); `undefined` is OTP's "no name" sentinel.
    InvalidName,
    /// Tried to register a non-local pid (OTP `bif.c` `register_2`).
    PidNotLocal(Pid),
    /// Tried to register a pid that is not alive (OTP `bif.c` `register_2`).
    ProcessNotAlive(Pid),
    /// Tried to register a pid that already holds another name (OTP
    /// `bif.c` `register_2`).
    PidAlreadyRegistered {
        /// The pid already holding a name.
        pid: Pid,
        /// The existing name the pid is registered under.
        existing: Atom,
    },
    /// A test told the stub to refuse this operation
    /// ([`StubSubstrate::refuse`]).
    Refused(&'static str),
}

impl fmt::Display for StubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StubError::NameAlreadyRegistered(name) => {
                write!(f, "name already registered: {}", name.as_str())
            }
            StubError::InvalidName => write!(f, "'undefined' is not a valid registered name"),
            StubError::PidNotLocal(pid) => write!(f, "pid not local: {pid:?}"),
            StubError::ProcessNotAlive(pid) => write!(f, "pid not alive: {pid:?}"),
            StubError::PidAlreadyRegistered { pid, existing } => {
                write!(
                    f,
                    "pid already registered as {}: {:?}",
                    existing.as_str(),
                    pid
                )
            }
            StubError::Refused(operation) => write!(f, "{operation} refused"),
        }
    }
}

impl std::error::Error for StubError {}

/// A recorded outbound operation the host performed against the substrate.
#[derive(Debug, Clone)]
pub enum StubSubstrateOp {
    /// A `send` call.
    Send {
        /// Where it was sent (rendered as the pid / name).
        target: String,
        /// The message term.
        message: Term,
    },
    /// A `reply_gen_call` call.
    GenCallReply {
        /// The caller pid the reply was addressed to.
        to: Pid,
        /// The reply term.
        reply: Term,
    },
    /// A `terminate_local` call.
    Terminate {
        /// The pid that was torn down.
        pid: Pid,
    },
    /// A `reply_spawn_request` call.
    SpawnReply {
        /// The request ref replied to.
        request_ref: Ref,
        /// The requester pid the reply was routed to (OTP `DOP_SPAWN_REPLY` `To`).
        requester: Pid,
        /// `true` for `Accepted`, `false` for `Refused`.
        accepted: bool,
    },
    /// A `request_apply` call (a `get_until` VM-apply yield).
    ///
    /// The stub does not host a VM, so it cannot evaluate the MFA itself.
    /// It records the request so a test driver can resolve it inline
    /// (apply its own tokenizer closure to `args`) and feed the
    /// apply-result message back to the device's mailbox. The substrate
    /// records the yield; the driver supplies the VM.
    RequestApply {
        /// The device pid the apply-result must be re-delivered to.
        device: Pid,
        /// The opaque token echoed back in the apply-result.
        token: u64,
        /// The module to apply (e.g. `io_lib`).
        module: Atom,
        /// The function to apply (e.g. `get_until`).
        function: Atom,
        /// The apply arguments (`[Continuation, Data, Enc, Xtra]`).
        args: Vec<Term>,
    },
}

/// The shared, `Send + Sync` op log: the stub records each outbound op
/// (send / gen_call reply / spawn reply / terminate) here so a test can assert
/// on them. Cloning shares the same queue.
#[derive(Clone, Default)]
pub struct StubOpLog {
    ops: Arc<Mutex<Vec<StubSubstrateOp>>>,
}

impl StubOpLog {
    fn record(&self, op: StubSubstrateOp) {
        self.ops.lock().expect("stub op log poisoned").push(op);
    }

    /// Snapshot the recorded ops.
    pub fn ops(&self) -> Vec<StubSubstrateOp> {
        self.ops.lock().expect("stub op log poisoned").clone()
    }
}

/// An in-memory `NodeSubstrate` impl used as a test double.
///
/// Spawned pids have no real mailbox; the unit type stands in for the
/// opaque `Mailbox` handle because tests feed synthetic events directly
/// through [`handle_event`](super::EchoHost::handle_event).
///
/// The `live` field is the in-memory process table: a pid joins it on
/// spawn and leaves it on `terminate_local`. It lets a test prove
/// `terminate_local` actually frees the process slot rather than being
/// a silent no-op.
pub struct StubSubstrate {
    node: Atom,
    /// This node incarnation's creation counter. Every pid this stub
    /// allocates carries it, and `is_local_pid` compares it, matching
    /// `Node`, whose `is_local_pid` rejects a same-node-name pid from
    /// a different incarnation.
    creation: u32,
    next_id: u32,
    names: HashMap<Atom, Pid>,
    live: HashSet<Pid>,
    /// Every monitor currently held through this stub, in arm order.
    ///
    /// A `Vec` rather than a map because arm order is load-bearing:
    /// [`monitor_ref`](StubSubstrate::monitor_ref) answers with the *most
    /// recent* monitor on a pid, and several monitors may be outstanding on
    /// the same target at once (a pg member in two groups, a global name
    /// re-registered over itself). `demonitor` removes the row by ref, so a
    /// released monitor stops being visible here -- which is what lets a
    /// substrate-generic test observe the release.
    monitors: Vec<StubMonitor>,
    /// Monitors that answered an immediate `noproc` instead of being recorded,
    /// in issue order.
    ///
    /// A real substrate delivers a `DOWN(noproc)` on the ref it just handed
    /// back; the stub delivers nothing, so a test driving a host's noproc path
    /// has to synthesise that DOWN -- and needs the ref the host was given.
    /// Kept apart from `monitors` so the held-monitor accessors stay honest:
    /// a noproc monitor is exactly the row that does *not* exist.
    noproc_monitors: Vec<StubMonitor>,
    log: StubOpLog,
    /// The deterministic timer engine: a monotonic millisecond clock and
    /// the set of armed timers. Driven by
    /// [`advance_clock`](StubSubstrate::advance_clock) so timer
    /// conformance is a fast, deterministic unit test with no sleeps.
    ///
    /// The stub is the reference substrate for the timer contract: the
    /// real nodes host no wheel and inherit the trait's unsupported
    /// default.
    clock_ms: u64,
    timers: Vec<ArmedTimer>,
    /// Operations a test told the stub to refuse, by trait method name.
    refused: HashSet<&'static str>,
}

/// One monitor the stub currently holds, as taken by `monitor` and released
/// by `demonitor`.
struct StubMonitor {
    /// The ref the stub allocated for this monitor.
    ref_: Ref,
    /// The watcher the host passed as `monitor`'s `from` argument. Recorded so
    /// a test can assert the monitor was taken *from* the pid the host claims
    /// to own -- a host that monitors from the wrong pid is a real bug OTP
    /// would surface as a DOWN landing in the wrong mailbox.
    from: Pid,
    /// The monitored target, exactly as the host supplied it. The stub does
    /// not resolve `Name` to a pid: it fires no DOWN, so the resolution has
    /// nothing to observe, and keeping the caller's shape lets a test assert
    /// which form the host asked for.
    target: MonitorTarget,
}

/// One armed timer in the stub's toy wheel.
struct ArmedTimer {
    ref_: Ref,
    dest: Pid,
    /// Absolute deadline on the stub's monotonic `clock_ms` epoch.
    deadline_ms: u64,
    msg: Term,
    /// `true` -> deliver `{timeout, Ref, Msg}` (start_timer shape); `false` ->
    /// deliver the bare `Msg` (send_after shape).
    wrapped: bool,
}

impl StubSubstrate {
    /// Build a stub substrate hosting pids under `node`.
    pub fn new(node: &str) -> Self {
        Self {
            node: Atom::from_utf8(node.as_bytes()).expect("valid node atom"),
            creation: 1,
            next_id: 1,
            names: HashMap::new(),
            live: HashSet::new(),
            monitors: Vec::new(),
            noproc_monitors: Vec::new(),
            log: StubOpLog::default(),
            clock_ms: 0,
            timers: Vec::new(),
            refused: HashSet::new(),
        }
    }

    /// Make `operation` (`"monitor"` or `"exit"`) fail with
    /// [`StubError::Refused`] until [`allow`](Self::allow) is called, so a
    /// test can drive a host's substrate-error path.
    pub fn refuse(&mut self, operation: &'static str) {
        self.refused.insert(operation);
    }

    /// Stop refusing `operation`.
    pub fn allow(&mut self, operation: &'static str) {
        self.refused.remove(operation);
    }

    fn check(&self, operation: &'static str) -> Result<(), StubError> {
        if self.refused.contains(operation) {
            return Err(StubError::Refused(operation));
        }
        Ok(())
    }

    /// Advance the stub's monotonic clock by `ms` and fire every timer
    /// whose deadline has now passed, delivering each as an ordinary
    /// message (a recorded `send`). A fired timer travels the same
    /// delivery path as the `!` operator: no new event variant is
    /// introduced.
    ///
    /// Fires in deadline order (arm order breaks ties), matching a real
    /// timer wheel. Made explicit here so timer conformance stays
    /// deterministic without wall-clock sleeps.
    pub fn advance_clock(&mut self, ms: u64) {
        self.clock_ms = self.clock_ms.saturating_add(ms);
        let now = self.clock_ms;

        // Stable partition: due timers out (in insertion order), the rest stay
        // armed. `sort_by_key` on a stable sort keeps arm order within a deadline.
        let mut due: Vec<ArmedTimer> = Vec::new();
        let mut still_armed: Vec<ArmedTimer> = Vec::new();
        for t in self.timers.drain(..) {
            if t.deadline_ms <= now {
                due.push(t);
            } else {
                still_armed.push(t);
            }
        }
        self.timers = still_armed;
        due.sort_by_key(|t| t.deadline_ms);

        for t in due {
            let delivered = if t.wrapped {
                Term::Tuple(vec![
                    Term::Atom(Atom::known("timeout")),
                    Term::Reference(t.ref_.clone()),
                    t.msg,
                ])
            } else {
                t.msg
            };
            // Deliver through the same recorded `send` path `!` uses.
            let _ = self.send(SendTarget::LocalPid(t.dest), delivered);
        }
    }

    /// The most recent still-held monitor ref for `pid`, if any.
    ///
    /// A test driver uses this to synthesise a `MonitorDown` carrying the
    /// exact ref the host expects. The host allocates the ref inside
    /// `monitor`, so without this accessor the test cannot feed the
    /// precise DOWN for a given child.
    ///
    /// Returns `None` once the monitor has been released by `demonitor` --
    /// which is what lets a substrate-generic test assert a host freed the
    /// monitor it took, without reaching into a concrete node's registry.
    pub fn monitor_ref(&self, pid: &Pid) -> Option<Ref> {
        self.monitors
            .iter()
            .rev()
            .find(|m| matches!(&m.target, MonitorTarget::Pid(p) if p == pid))
            .map(|m| m.ref_.clone())
    }

    /// Every still-held monitor ref targeting `pid`, in arm order.
    ///
    /// A pid can carry several monitors at once (a pg member joined to two
    /// groups, a global name whose holder is monitored per registration), and
    /// [`monitor_ref`](StubSubstrate::monitor_ref) only answers with the last.
    /// A test that has to prove all of them were taken -- or that releasing
    /// one left the others intact -- reads this.
    pub fn monitor_refs(&self, pid: &Pid) -> Vec<Ref> {
        self.monitors
            .iter()
            .filter(|m| matches!(&m.target, MonitorTarget::Pid(p) if p == pid))
            .map(|m| m.ref_.clone())
            .collect()
    }

    /// The watcher a still-held monitor was taken from -- `monitor`'s `from`
    /// argument.
    ///
    /// A host that monitors from the wrong pid routes its DOWNs to the wrong
    /// mailbox; the real nodes catch that through delivery, and this accessor
    /// is how a stub-tier test catches it without one.
    pub fn monitor_watcher(&self, ref_: &Ref) -> Option<Pid> {
        self.find_monitor(ref_).map(|m| m.from.clone())
    }

    /// The target a still-held monitor was taken against, exactly as the host
    /// supplied it (`Pid` or `Name`).
    pub fn monitor_target(&self, ref_: &Ref) -> Option<MonitorTarget> {
        self.find_monitor(ref_).map(|m| m.target.clone())
    }

    /// Whether `ref_` names a monitor the stub still holds.
    pub fn is_monitored(&self, ref_: &Ref) -> bool {
        self.find_monitor(ref_).is_some()
    }

    /// The number of monitors the stub currently holds.
    ///
    /// The stub-tier analogue of a node's monitor-registry length: a host that
    /// takes a monitor it can never fire, or forgets to release one, shows up
    /// here as a count that does not return to zero.
    ///
    /// A monitor is released by `demonitor` and by nothing else.
    /// `terminate_local` does not silently drop the rows targeting the dead
    /// pid the way a real node does when the DOWN fires, because the stub
    /// delivers no DOWN: dropping them would let a host that never reacted to
    /// the (synthesised) DOWN read as if it had.
    pub fn monitor_count(&self) -> usize {
        self.monitors.len()
    }

    /// The ref of the most recent monitor on `pid` that answered an immediate
    /// `noproc` -- the target was already gone, so nothing was recorded.
    ///
    /// A real substrate delivers `DOWN(noproc)` on this ref straight away. The
    /// stub delivers no signals, so a test that drives a host's noproc path
    /// reads the ref here and synthesises the DOWN the node would have sent.
    /// Distinct from [`monitor_ref`](StubSubstrate::monitor_ref), which only
    /// answers for monitors that are actually held.
    pub fn noproc_monitor_ref(&self, pid: &Pid) -> Option<Ref> {
        self.noproc_monitors
            .iter()
            .rev()
            .find(|m| matches!(&m.target, MonitorTarget::Pid(p) if p == pid))
            .map(|m| m.ref_.clone())
    }

    fn find_monitor(&self, ref_: &Ref) -> Option<&StubMonitor> {
        self.monitors.iter().find(|m| &m.ref_ == ref_)
    }

    /// Whether monitoring `target` must answer with an immediate
    /// `DOWN(noproc)` and record nothing.
    ///
    /// Mirrors the rule both nodes implement: OTP's `monitor/2` BIF installs
    /// the monitor at the target with `erts_proc_sig_send_monitor` and, when
    /// that fails because the target is not a live process, calls
    /// `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target, am_noproc)`
    /// instead of recording anything (`bif.c`, the `monitor` static function,
    /// `local_process:` label). Two shapes reach it here: a pid carrying this
    /// stub's node atom that is not in the process table (never spawned, or
    /// terminated), which also covers a stale-incarnation self pid; and a name
    /// that resolves to nothing live.
    ///
    /// A remote pid is not one of them -- the owning node is authoritative for
    /// remote liveness, so the monitor is recorded and the DOWN would arrive
    /// over the wire.
    fn monitor_is_noproc(&self, target: &MonitorTarget) -> bool {
        match target {
            MonitorTarget::Pid(pid) => pid.node() == &self.node && !self.live.contains(pid),
            MonitorTarget::Name(name) => self
                .names
                .get(name)
                .is_none_or(|pid| !self.live.contains(pid)),
        }
    }

    /// The recorded outbound operations, for test assertions.
    pub fn ops(&self) -> Vec<StubSubstrateOp> {
        self.log.ops()
    }

    /// Whether `pid` is still in the in-memory process table (spawned,
    /// not yet terminated).
    pub fn is_live(&self, pid: &Pid) -> bool {
        self.live.contains(pid)
    }

    /// The number of live processes in the in-memory process table.
    pub fn live_count(&self) -> usize {
        self.live.len()
    }

    fn alloc_pid(&mut self) -> Pid {
        let id = self.next_id;
        self.next_id += 1;
        Pid::new(self.node.clone(), id, 0, self.creation)
    }

    fn alloc_ref(&mut self) -> Ref {
        let id = self.next_id;
        self.next_id += 1;
        Ref::new(self.node.clone(), 1, &[id, 0, 0]).expect("valid ref")
    }

    fn render_target(target: &SendTarget) -> String {
        // Local and remote pid targets render distinctly so a foreign-driver
        // test can assert which routing branch a host's `send` selected (the
        // `is_local_pid` classification), not merely that a send happened.
        match target {
            SendTarget::LocalPid(p) => format!("local_pid:{p:?}"),
            SendTarget::RemotePid(p) => format!("remote_pid:{p:?}"),
            SendTarget::LocalName(n) => format!("name:{}", n.as_str()),
            SendTarget::RemoteName { node, name } => {
                format!("name:{}@{:?}", name.as_str(), node)
            }
            SendTarget::AliasRef { alias_ref, .. } => format!("alias:{alias_ref:?}"),
        }
    }
}

impl NodeSubstrate for StubSubstrate {
    type Mailbox = ();
    type Error = StubError;

    fn local_pid(&mut self) -> Pid {
        self.alloc_pid()
    }

    fn local_ref(&mut self) -> Ref {
        self.alloc_ref()
    }

    fn spawn_local(&mut self, _options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error> {
        let pid = self.alloc_pid();
        self.live.insert(pid.clone());
        Ok((pid, ()))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        _options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error> {
        if self.names.contains_key(&name) {
            return Err(StubError::NameAlreadyRegistered(name));
        }
        let pid = self.alloc_pid();
        self.names.insert(name, pid.clone());
        self.live.insert(pid.clone());
        Ok((pid, ()))
    }

    fn terminate_local(&mut self, pid: &Pid) {
        // Free the process slot: drop it from the process table and unbind any
        // name it held. Idempotent -- terminating an unknown pid is a no-op.
        self.live.remove(pid);
        self.names.retain(|_, registered| registered != pid);
        self.log
            .record(StubSubstrateOp::Terminate { pid: pid.clone() });
    }

    fn send(&mut self, target: SendTarget, message: Term) -> Result<(), Self::Error> {
        self.log.record(StubSubstrateOp::Send {
            target: Self::render_target(&target),
            message,
        });
        Ok(())
    }

    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error> {
        // OTP hands back a ref either way; what differs is whether anything is
        // recorded. A target that is already gone answers with an immediate
        // `DOWN(noproc)` and records nothing, so a caller cannot leave one
        // permanently unfireable row behind per dead-target monitor. The stub
        // delivers no signals, so it models the "records nothing" half; the
        // "fires noproc" half is pinned for the real substrates by the
        // battery's signal tier.
        self.check("monitor")?;
        let ref_ = self.alloc_ref();
        let row = StubMonitor {
            ref_: ref_.clone(),
            from,
            target,
        };
        if self.monitor_is_noproc(&row.target) {
            self.noproc_monitors.push(row);
        } else {
            self.monitors.push(row);
        }
        Ok(ref_)
    }

    fn demonitor(&mut self, _from: Pid, ref_: Ref) -> Result<(), Self::Error> {
        // Release the row. Removing by ref alone, without checking `from`,
        // matches both nodes: `NodeCore::demonitor` removes whatever the ref
        // names and uses `from` only to address the outbound `DEMONITOR_P`.
        // An unknown or already-released ref removes nothing, matching OTP's
        // `demonitor/1` on a stale ref.
        self.monitors.retain(|m| m.ref_ != ref_);
        Ok(())
    }

    fn link(&mut self, _from: Pid, _to: LinkTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn unlink(&mut self, _from: Pid, _to: LinkTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn exit(&mut self, _to: Pid, _reason: Term) -> Result<(), Self::Error> {
        self.check("exit")
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
        // Mirror the Node siblings' OTP-fidelity `register/2` rules.
        if name.as_str() == "undefined" {
            return Err(StubError::InvalidName);
        }
        if !self.is_local_pid(&pid) {
            return Err(StubError::PidNotLocal(pid));
        }
        if !self.is_process_alive(&pid) {
            return Err(StubError::ProcessNotAlive(pid));
        }
        if let Some((existing, _)) = self.names.iter().find(|(_, p)| *p == &pid) {
            return Err(StubError::PidAlreadyRegistered {
                pid,
                existing: existing.clone(),
            });
        }
        if self.names.contains_key(&name) {
            return Err(StubError::NameAlreadyRegistered(name));
        }
        self.names.insert(name, pid);
        Ok(())
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.names.remove(&name);
        Ok(())
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.names.get(name).cloned()
    }

    fn is_process_alive(&self, pid: &Pid) -> bool {
        // Matching the Node contract: a local pid is live iff it is still in the
        // toy process table (spawned, not yet terminated); a non-local pid reads
        // as alive (the owning node is authoritative for remote liveness, so we
        // do not claim a remote process is dead).
        if self.is_local_pid(pid) {
            self.live.contains(pid)
        } else {
            true
        }
    }

    fn is_local_pid(&self, pid: &Pid) -> bool {
        // Local iff the pid carries this stub's node atom AND its creation --
        // matching `Node::is_local_pid`, which rejects a same-node-name pid from
        // a different incarnation. The DREAM-shaped analogue of comparing against
        // the node's own (name, creation) identity.
        pid.node() == &self.node && pid.creation() == self.creation
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), Self::Error> {
        self.log.record(StubSubstrateOp::GenCallReply {
            to: envelope.from_pid.clone(),
            reply,
        });
        Ok(())
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        // The stub does no wire dispatch and keeps no out-of-band reply slot, so
        // the requester it routes the reply to is exactly the host-supplied
        // `requester` (OTP `DOP_SPAWN_REPLY` `To`) -- the DREAM stash-free shape.
        // It records the host's accept/refuse decision and the requester so a
        // cross-substrate test can assert the routing.
        self.log.record(StubSubstrateOp::SpawnReply {
            request_ref: request_ref.clone(),
            requester: requester.clone(),
            accepted: matches!(response, SpawnResponse::Accepted { .. }),
        });
        Ok(())
    }

    fn request_apply(
        &mut self,
        device: Pid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
    ) -> Result<(), Self::Error> {
        // The stub hosts no VM, so it records the apply yield rather than
        // evaluating the MFA. A test driver reads this op, resolves it inline
        // with its own tokenizer closure, and feeds the apply-result back via
        // `FileHost::handle_device_event` -- the DREAM trampoline in miniature.
        self.log.record(StubSubstrateOp::RequestApply {
            device,
            token,
            module,
            function,
            args,
        });
        Ok(())
    }

    fn start_timer(
        &mut self,
        _owner: Pid,
        dest: Pid,
        after_ms: u64,
        msg: Term,
        wrapped: bool,
    ) -> Result<Ref, TimerError<Self::Error>> {
        // The stub hosts a toy wheel, so it overrides the trait's unsupported
        // default: arm the timer on the deterministic clock and hand back a
        // fresh ref. `owner` carries no bookkeeping in the toy engine -- `dest`
        // is the delivery target.
        let ref_ = self.alloc_ref();
        self.timers.push(ArmedTimer {
            ref_: ref_.clone(),
            dest,
            deadline_ms: self.clock_ms.saturating_add(after_ms),
            msg,
            wrapped,
        });
        Ok(ref_)
    }

    fn cancel_timer(
        &mut self,
        _owner: Pid,
        r: &Ref,
    ) -> Result<Option<u64>, TimerError<Self::Error>> {
        // OTP `erlang:cancel_timer/1` (`erl_hl_timer.c` `return_info`): the
        // milliseconds left for a still-armed timer, or `false` (here `None`)
        // when it had already fired, been cancelled, or never existed. A fired
        // timer is no longer in `timers` (advance_clock drained it), so a
        // cancel-after-fire falls through to `None` -- the same answer as an
        // unknown ref, matching OTP's single `false`.
        if let Some(idx) = self.timers.iter().position(|t| &t.ref_ == r) {
            let t = self.timers.remove(idx);
            Ok(Some(t.deadline_ms.saturating_sub(self.clock_ms)))
        } else {
            Ok(None)
        }
    }
}

impl ConformanceSubject for StubSubstrate {
    type Substrate = StubSubstrate;

    fn substrate(&mut self) -> &mut StubSubstrate {
        self
    }

    /// The stub delivers no mailbox events.
    ///
    /// Its mailbox handle is `()` and its exit, link, and monitor ops
    /// are recorded no-ops, so it runs only the identity tier and never
    /// observes. Returns an empty vector.
    fn observe(_mailbox: &mut ()) -> Vec<Observed> {
        Vec::new()
    }
}
