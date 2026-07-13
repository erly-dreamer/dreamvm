//! Build the in-scheduler side of an OTP gen_call.

use dreamvm_bif_traits::EnvOps;
use dreamvm_term::{Pid as TermPid, Ref as TermRef, Term};

use crate::request::Request;

/// The correlation refs returned by [`gen_call_send`].
///
/// An in-scheduler caller watches these refs for either `{Ref, Reply}` or a
/// matching process `DOWN`. Off-VM callers use the runtime's alias-backed call
/// path instead.
#[derive(Debug, Clone)]
pub struct GenCallRefs {
    /// The reply ref -- matched at element 0 of the `{Ref, Reply}` reply.
    pub reply: TermRef,
    /// The monitor ref -- matched at element 1 of `{'DOWN', Ref, ..}`. Equal to
    /// [`reply`](Self::reply) in the local-infinity form (one ref serves both).
    pub monitor: TermRef,
}

impl GenCallRefs {
    /// Return the distinct refs that an awaiting mailbox scan must watch.
    pub fn watch(&self) -> Vec<TermRef> {
        if self.reply == self.monitor {
            vec![self.reply.clone()]
        } else {
            vec![self.reply.clone(), self.monitor.clone()]
        }
    }
}

/// Why [`gen_call_send`] could not issue the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenCallError {
    /// The server could not be monitored (not alive, or not a local process):
    /// there is no one to call and no ref to await on.
    NoProc,
    /// `erlang:send` of the request rejected the target as structurally invalid.
    SendFailed,
}

/// Monitor `server`, send an OTP `$gen_call` request, and return the refs the
/// caller must await.
///
/// This emits OTP's local-infinity plain-reference form
/// (`{'$gen_call', {self, Mref}, Req}`), where `Mref = monitor(process,
/// Server)` is both the reply tag and the monitor ref. The reply is
/// `{Mref, Reply}`. The alias form used by timeout-aware and off-VM callers is
/// handled by the runtime call path instead.
///
/// The generic environment accepts concrete implementations and
/// `&mut dyn EnvOps`, which is the form available to BIF bodies.
///
/// # Errors
///
/// Returns [`GenCallError::NoProc`] when the target cannot be monitored and
/// [`GenCallError::SendFailed`] when the request cannot be sent.
pub fn gen_call_send<E: EnvOps + ?Sized, R: Request>(
    env: &mut E,
    server: &erly_symbols::Pid,
    req: R,
) -> Result<GenCallRefs, GenCallError> {
    // Monitoring the server both mints the correlation ref and gives the caller
    // the DOWN it needs if the server dies mid-call (the OTP local-infinity
    // do_call contract). `None` means the server is not a monitorable local
    // process -- nothing to call.
    let mref = env.monitor(server).ok_or(GenCallError::NoProc)?;
    let self_pid = env.self_pid();

    // {'$gen_call', {self(), Mref}, Req}
    let tag = Term::reference(TermRef::new(mref.clone()));
    let from = Term::tuple2(Term::pid(TermPid::new(self_pid)), tag);
    let req_term = dreamvm_nif::encode_owned_to_term(req);
    let envelope = Term::tuple3(gen_call_atom(), from, req_term);

    env.send(&Term::pid(TermPid::new(server.clone())), envelope)
        .map_err(|_| GenCallError::SendFailed)?;

    let mref = TermRef::new(mref);
    Ok(GenCallRefs {
        reply: mref.clone(),
        monitor: mref,
    })
}

/// The atom `'$gen_call'` (first-party name -> untabled; bounded by the type).
#[inline]
fn gen_call_atom() -> Term {
    Term::atom(erly_symbols::Atom::known("$gen_call"))
}
