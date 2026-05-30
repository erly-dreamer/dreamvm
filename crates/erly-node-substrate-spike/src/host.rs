//! The minimal gen_server-style host, generic over the substrate.

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_symbols::{Atom, Pid};

/// A trivial gen_server-style host: init, one `handle_call`, reply.
///
/// It registers itself under a name at [`start`](Self::start), then on each
/// fed-in [`SubstrateEvent::GenCall`] whose request is `{echo, X}` it replies
/// `X` via [`NodeSubstrate::reply_gen_call`].
///
/// The host is the whole point of the spike: this code is generic over
/// `S: NodeSubstrate` and compiles + runs identically against a real
/// `erly-node-blocking` `Node` and the foreign-scheduler `StubSubstrate`.
pub struct EchoHost<S: NodeSubstrate> {
    pid: Pid,
    mailbox: S::Mailbox,
}

impl<S: NodeSubstrate> EchoHost<S> {
    /// Spawn the host process under `name` and remember its own pid (its OTP
    /// `init/1` analogue).
    pub fn start(substrate: &mut S, name: Atom) -> Result<Self, S::Error> {
        let (pid, mailbox) = substrate.spawn_local_named(name, SpawnOptions::default())?;
        Ok(Self { pid, mailbox })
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

    /// Handle one driver-fed event.
    ///
    /// On `GenCall { {echo, X} }` it replies `X`. Other events / shapes are
    /// ignored (this is a spike, not a complete gen_server).
    pub fn handle_event(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), S::Error> {
        if let SubstrateEvent::GenCall { envelope } = event
            && let Some(payload) = echo_payload(&envelope.request)
        {
            substrate.reply_gen_call(&envelope, payload)?;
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
