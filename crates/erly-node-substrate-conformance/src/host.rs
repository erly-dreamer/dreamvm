//! The minimal gen_server-style host, generic over the substrate.

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, Pid, Ref};

/// A recorded observation from `EchoHost::handle_event`.
///
/// The cross-substrate tests feed synthetic events into `EchoHost` and assert
/// that the same event shape is observed regardless of which substrate drives
/// the host. Identity fields (pids, refs) that are substrate-minted and
/// legitimately differ between implementations are stripped; only the
/// content the host observes is retained.
#[derive(Debug, Clone, PartialEq)]
pub enum EchoObservation {
    /// A plain message was delivered to the mailbox.
    Message(Term),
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
        target: erly_node_substrate::MonitorDownTarget,
        /// The DOWN reason.
        reason: Term,
    },
    /// A `'$gen_call'` was handled and the reply was dispatched.
    GenCallReplied {
        /// The reply payload echoed back.
        reply: Term,
    },
}

/// A trivial gen_server-style host: init, one `handle_call`, reply.
///
/// It registers itself under a name at [`start`](Self::start), then on each
/// fed-in [`SubstrateEvent::GenCall`] whose request is `{echo, X}` it replies
/// `X` via [`NodeSubstrate::reply_gen_call`].
///
/// Beyond `GenCall`, the host also records `Message`, `Exit`, and
/// `MonitorDown` events in an observation log so the cross-substrate tests
/// can assert the same event shape lands regardless of which substrate drives
/// the host.
///
/// The host is the whole point of the spike: this code is generic over
/// `S: NodeSubstrate` and compiles + runs identically against a real
/// `erly-node-blocking` `Node` and the foreign-scheduler `StubSubstrate`.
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

    /// The mailbox the host owns. A real driver reads this to produce the
    /// [`SubstrateEvent`]s it feeds back into [`handle_event`](Self::handle_event);
    /// the spike feeds synthetic events directly, so the handle is exposed only
    /// for completeness.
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
    /// On `GenCall { {echo, X} }` it replies `X` and records a
    /// [`EchoObservation::GenCallReplied`]. `Message`, `Exit`, and
    /// `MonitorDown` events are recorded directly. Other event shapes
    /// (SysCall, SpawnRequest, NodeUp, NodeDown) are silently ignored.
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
            // SysCall, SpawnRequest, NodeUp, NodeDown: not exercised in the
            // spike -- they involve more substrate state and would balloon the
            // test surface. Deferred for a follow-up sweep when their
            // cross-substrate semantics need verification.
            _ => {}
        }
        Ok(())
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
