//! Build the in-scheduler side of an OTP gen_call.

use dreamvm_bif_traits::EnvOps;
use dreamvm_term::{Pid, Ref as TermRef, Term};

use crate::request::Request;

/// The correlation ref returned by [`gen_call_send`].
///
/// OTP's local-infinity call form uses one monitor ref for both `{Ref, Reply}`
/// and the matching process `DOWN`. Off-VM callers use the runtime's
/// alias-backed call path instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenCallRef(TermRef);

impl GenCallRef {
    /// The ref carried by either the reply or the process `DOWN`.
    pub fn reference(&self) -> &TermRef {
        &self.0
    }

    /// Return the refs an awaiting mailbox scan must watch.
    pub fn watch(&self) -> Vec<TermRef> {
        vec![self.0.clone()]
    }
}

/// Why [`gen_call_send`] could not issue the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenCallError {
    /// The caller targeted its own process.
    ///
    /// A synchronous call cannot be serviced while that same process waits for
    /// the reply, so OTP exits with `calling_self` before monitoring or sending.
    CallingSelf,
    /// The server could not be monitored (not alive, or not a local process):
    /// there is no one to call and no ref to await on.
    NoProc,
    /// `erlang:send` of the request rejected the target as structurally invalid.
    SendFailed,
}

impl std::fmt::Display for GenCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CallingSelf => f.write_str("synchronous call targeted the calling process"),
            Self::NoProc => f.write_str("call target is not a monitorable local process"),
            Self::SendFailed => f.write_str("call request could not be sent"),
        }
    }
}

impl std::error::Error for GenCallError {}

/// Monitor `server`, send an OTP `$gen_call` request, and return the ref the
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
/// Returns [`GenCallError::CallingSelf`] before any monitor or send side effect
/// when the target is the caller, [`GenCallError::NoProc`] when the target
/// cannot be monitored, and [`GenCallError::SendFailed`] when the request
/// cannot be sent.
pub fn gen_call_send<E: EnvOps + ?Sized, R: Request>(
    env: &mut E,
    server: &Pid,
    req: R,
) -> Result<GenCallRef, GenCallError> {
    let self_pid = env.self_pid();
    if server == &self_pid {
        return Err(GenCallError::CallingSelf);
    }

    // Monitoring the server both mints the correlation ref and gives the caller
    // the DOWN it needs if the server dies mid-call (the OTP local-infinity
    // do_call contract). `None` means the server is not a monitorable local
    // process -- nothing to call.
    let mref = env.monitor(server).ok_or(GenCallError::NoProc)?;

    // {'$gen_call', {self(), Mref}, Req}
    let tag = Term::reference(mref.clone());
    let from = Term::tuple2(Term::pid(self_pid), tag);
    let req_term = dreamvm_nif::encode_owned_to_term(req);
    let envelope = Term::tuple3(gen_call_atom(), from, req_term);

    env.send(&Term::pid(server.clone()), envelope)
        .map_err(|_| GenCallError::SendFailed)?;

    Ok(GenCallRef(mref))
}

/// The `'$gen_call'` atom used by OTP's request envelope.
#[inline]
fn gen_call_atom() -> Term {
    Term::atom(erly_symbols::Atom::known("$gen_call"))
}
