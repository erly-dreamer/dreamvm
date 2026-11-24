//! [`EchoHost`]: a minimal gen_server-style host, generic over the
//! substrate.
//!
//! The host is the fixture for cross-substrate tests: the same code
//! runs unchanged over a real node (`erly-node-blocking` or
//! `erly-node-tokio`) and over [`StubSubstrate`](super::StubSubstrate).

use dreamvm_core_actor::substrate::{
    GenCallEnvelope, NodeSubstrate, SpawnOptions, SpawnResponse, SubstrateEvent, SystemMessage,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

/// A recorded observation from `EchoHost::handle_event`.
///
/// Cross-substrate tests feed synthetic events into [`EchoHost`] and
/// assert that the same event shape is observed regardless of which
/// substrate drives the host. Identity fields (pids, refs) that differ
/// between implementations are stripped; only the content the host
/// observes is retained.
#[derive(Debug, Clone, PartialEq)]
pub enum EchoObservation {
    /// A plain message was delivered to the mailbox.
    Message(Term),
    /// A `'$gen_cast'` was delivered (fire-and-forget; the host records the
    /// stripped inner payload).
    Cast(Term),
    /// A trapped exit signal was delivered (the host traps exits).
    Exit {
        /// The pid the exit came from.
        from: Pid,
        /// The exit reason.
        reason: Term,
    },
    /// A monitor fired DOWN.
    MonitorDown {
        /// The monitor ref.
        ref_: Ref,
        /// The monitored target (pid or `{name, node}` pair).
        target: dreamvm_core_actor::substrate::MonitorDownTarget,
        /// The DOWN reason.
        reason: Term,
    },
    /// A `'$gen_call'` was handled and the reply was dispatched.
    GenCallReplied {
        /// The reply payload echoed back.
        reply: Term,
    },
    /// A `sys`-protocol message was handled and the reply was dispatched.
    ///
    /// The host answers the request via `reply_gen_call` (the sys and
    /// gen_call reply tags share the same wire shape) and records the reply
    /// payload it sent back.
    SysCallReplied {
        /// The reply payload sent to the caller.
        reply: Term,
    },
    /// An inbound `SPAWN_REQUEST` was handled and a reply was dispatched.
    ///
    /// `accepted` is `true` when the host replied `SpawnResponse::Accepted`
    /// with a freshly-spawned pid, `false` when it refused.
    SpawnRequestReplied {
        /// Whether the host accepted (`true`) or refused (`false`).
        accepted: bool,
    },
    /// A peer node came up.
    NodeUp(NodeName),
    /// A peer node went down.
    NodeDown {
        /// The peer node that went down.
        node: NodeName,
        /// The down reason as a term.
        reason: Term,
    },
}

/// A minimal gen_server-style host: init, one `handle_call`, reply.
///
/// Registers itself under a name at [`start`](Self::start), then on each
/// fed-in [`SubstrateEvent::GenCall`] whose request is `{echo, X}` it
/// replies `X` via [`NodeSubstrate::reply_gen_call`].
///
/// Beyond `GenCall`, the host records `Message`, `Cast`, `Exit`,
/// `MonitorDown`, `SysCall`, `SpawnRequest`, `NodeUp`, and `NodeDown`
/// events in an observation log so cross-substrate tests can assert the
/// same event shape lands regardless of which substrate drives the host.
///
/// Generic over `S: NodeSubstrate`: the same code runs unchanged over a
/// real node (`erly-node-blocking`, `erly-node-tokio`) and over
/// [`StubSubstrate`](super::StubSubstrate).
pub struct EchoHost<S: NodeSubstrate> {
    pid: Pid,
    mailbox: S::Mailbox,
    observations: Vec<EchoObservation>,
}

impl<S: NodeSubstrate> EchoHost<S> {
    /// Spawn the host process under `name` and remember its own pid (its OTP
    /// `init/1` analogue).
    pub fn start(substrate: &mut S, name: Atom) -> Result<Self, S::Error> {
        let (pid, mailbox) = substrate.spawn_local_named(name, SpawnOptions::default())?;
        Ok(Self {
            pid,
            mailbox,
            observations: Vec::new(),
        })
    }

    /// The host's own pid (its registered process identity).
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// The mailbox the host owns.
    ///
    /// A real driver reads the mailbox to produce the [`SubstrateEvent`]s
    /// it feeds back into [`handle_event`](Self::handle_event). The
    /// cross-substrate tests feed synthetic events directly and do not
    /// read the mailbox.
    pub fn mailbox(&self) -> &S::Mailbox {
        &self.mailbox
    }

    /// All observations recorded since the last call to
    /// [`drain_observations`](Self::drain_observations).
    pub fn observations(&self) -> &[EchoObservation] {
        &self.observations
    }

    /// Drain and return all recorded observations, clearing the log.
    pub fn drain_observations(&mut self) -> Vec<EchoObservation> {
        std::mem::take(&mut self.observations)
    }

    /// Handle one driver-fed event.
    ///
    /// On `GenCall { {echo, X} }` the host replies `X` and records an
    /// [`EchoObservation::GenCallReplied`]. `Message`, `Cast`, `Exit`,
    /// and `MonitorDown` events are recorded directly. A `SysCall` is
    /// answered via [`NodeSubstrate::reply_gen_call`] (the sys reply
    /// shares the gen_call reply shape); a `SpawnRequest` is accepted
    /// with a freshly-spawned local pid; `NodeUp` / `NodeDown` are
    /// recorded.
    ///
    /// `Cast` is the one inbound shape that produces no reply: OTP casts
    /// are fire-and-forget, so the host records the payload and replies
    /// nothing.
    pub fn handle_event(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), S::Error> {
        match event {
            SubstrateEvent::Message(term) => {
                self.observations.push(EchoObservation::Message(term));
            }
            SubstrateEvent::Exit { from, reason } => {
                self.observations
                    .push(EchoObservation::Exit { from, reason });
            }
            SubstrateEvent::MonitorDown {
                ref_,
                target,
                reason,
            } => {
                self.observations.push(EchoObservation::MonitorDown {
                    ref_,
                    target,
                    reason,
                });
            }
            SubstrateEvent::GenCall { envelope } => {
                if let Some(payload) = echo_payload(&envelope.request) {
                    substrate.reply_gen_call(&envelope, payload.clone())?;
                    self.observations
                        .push(EchoObservation::GenCallReplied { reply: payload });
                }
            }
            SubstrateEvent::Cast { msg } => {
                self.observations.push(EchoObservation::Cast(msg));
            }
            SubstrateEvent::SysCall {
                from_pid,
                tag,
                message,
            } => {
                // The sys reply shares the gen_call reply wire shape: OTP's
                // `handle_system_msg` answers via `gen:reply(From, Reply)`
                // (sys.erl:823-840), and `send_system_msg` is itself a
                // `gen:call(Name, system, Request)` (sys.erl:748-758). So a
                // host answers a SysCall through the same `reply_gen_call`
                // seam, reconstructing the envelope from `from_pid` and `tag`.
                let reply = sys_reply_payload(&message);
                let envelope = GenCallEnvelope {
                    from_pid,
                    tag,
                    request: Term::Atom(Atom::known("system")),
                };
                substrate.reply_gen_call(&envelope, reply.clone())?;
                self.observations
                    .push(EchoObservation::SysCallReplied { reply });
            }
            SubstrateEvent::SpawnRequest { request } => {
                // Accept: spawn a local child and reply with its pid. The peer's
                // SPAWN_REPLY carries this pid (erl_process.c SPAWN_REQUEST). The
                // host must reply by `request.ref_` or the requester's spawn
                // monitor times out.
                let (pid, _mailbox) = substrate.spawn_local(SpawnOptions::default())?;
                substrate.reply_spawn_request(
                    &request.ref_,
                    &request.from,
                    SpawnResponse::accepted(pid),
                )?;
                self.observations
                    .push(EchoObservation::SpawnRequestReplied { accepted: true });
            }
            SubstrateEvent::NodeUp(node) => {
                self.observations.push(EchoObservation::NodeUp(node));
            }
            SubstrateEvent::NodeDown { node, reason } => {
                self.observations
                    .push(EchoObservation::NodeDown { node, reason });
            }
        }
        Ok(())
    }
}

/// The reply payload the host returns for a `sys`-protocol message.
///
/// `get_state` / `get_status` carry a state term in a real OTP host; this
/// fixture answers a fixed `ok` for the no-payload control messages and
/// echoes the requested-reason term for `terminate`, which is enough to
/// prove the reply lands on the caller through
/// [`NodeSubstrate::reply_gen_call`].
fn sys_reply_payload(message: &SystemMessage) -> Term {
    match message {
        SystemMessage::Terminate { reason } => reason.clone(),
        _ => Term::Atom(Atom::known("ok")),
    }
}

/// Match `{echo, X}` and return a clone of `X`.
fn echo_payload(request: &Term) -> Option<Term> {
    match request {
        Term::Tuple(elements) if elements.len() == 2 => match &elements[0] {
            Term::Atom(a) if a.as_str() == "echo" => Some(elements[1].clone()),
            _ => None,
        },
        _ => None,
    }
}
